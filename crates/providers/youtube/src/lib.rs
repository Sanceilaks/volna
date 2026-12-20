//! Resolve public YouTube links and open an audio-only HTTPS representation.

mod diagnostics;
#[cfg(test)]
mod fixture;
mod link;
mod player;
mod playlist;
mod search;
mod solver;

use std::time::{Duration, Instant};

use futures_util::TryStreamExt;
use http::HeaderValue;
use reqwest::{Client, Response, StatusCode, redirect::Policy};
use url::Url;
use volna_core::{
    AudioFormat, AudioStream, MetadataFuture, OpenAudioFuture, Provider, ResolveError,
};

use crate::{
    diagnostics::{Request, check_status},
    player::{Format, NO_AUDIO, Player, WatchContext},
    solver::{Solved, Solver},
};

const WEB: &str = "https://www.youtube.com";
const BAD_RESPONSE: ResolveError = ResolveError::Upstream("youtube_bad_response");
const BAD_PATH: ResolveError = ResolveError::UnsupportedPath("youtube_unsupported_path");
const PLAYER_API: &str = "https://www.youtube.com/youtubei/v1/player?prettyPrint=false";
const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15";
const DOCUMENT_LIMIT: usize = 6 * 1024 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const UNAVAILABLE: ResolveError = ResolveError::Upstream("youtube_unavailable");
const PLAYBACK_RESTRICTED: ResolveError = ResolveError::Upstream("youtube_playback_restricted");

/// YouTube adapter for public video audio and video or playlist metadata.
#[derive(Clone)]
pub struct YouTube {
    http: Client,
    media: Client,
    solver: Solver,
    web: Url,
}

impl YouTube {
    /// Build pooled clients for YouTube documents and Google Video audio.
    pub fn new() -> Self {
        Self::with_transport(&volna_core::OutboundRoute::default())
            .expect("YouTube HTTP clients build")
    }

    /// Builds pooled document, challenge and media clients with one route.
    pub fn with_transport(route: &volna_core::OutboundRoute) -> reqwest::Result<Self> {
        Ok(Self {
            http: build_client(allowed_document, Some(REQUEST_TIMEOUT), route)?,
            media: build_client(allowed_media, None, route)?,
            solver: Solver::new(),
            web: Url::parse(WEB).expect("constant YouTube origin"),
        })
    }

    #[cfg(test)]
    pub(crate) fn with_origins(web: Url) -> Self {
        let allowed = web.clone();
        let http = Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .redirect(Policy::custom(move |attempt| {
                if attempt.previous().len() >= 5
                    || attempt.url().origin() != allowed.origin()
                    || attempt.url().scheme() != allowed.scheme()
                {
                    attempt.error("YouTube redirect target is not allowed")
                } else {
                    attempt.follow()
                }
            }))
            .build()
            .expect("YouTube test HTTP client");
        Self {
            media: http.clone(),
            http,
            solver: Solver::new(),
            web,
        }
    }

    async fn watch(&self, request: Request<'_>) -> Result<WatchContext, ResolveError> {
        let started = Instant::now();
        let response = self
            .http
            .get(link::watch_url(request.video_id))
            .send()
            .await
            .map_err(|error| request.transport("watch", &error))?;
        let html = document(response, request, "watch", started).await?;
        let watch = WatchContext::parse(&String::from_utf8_lossy(&html));
        log::debug!(
            "youtube.watch.context {request} visitor_present={} signature_timestamp={:?} player_revision={} body_bytes={}",
            watch.visitor_id.is_some(),
            watch.signature_timestamp,
            watch
                .script_url
                .as_ref()
                .map_or("-", diagnostics::player_revision),
            html.len()
        );
        Ok(watch)
    }

    async fn player(
        &self,
        context: Request<'_>,
        watch: &WatchContext,
    ) -> Result<Player, ResolveError> {
        // The anonymous visionOS client follows yt-dlp's YouTube client profile.
        log::debug!("youtube.player.request {context} client=visionos client_version=1.02");
        let mut request = self
            .http
            .post(PLAYER_API)
            .header("Origin", WEB)
            .header("X-YouTube-Client-Name", "101")
            .header("X-YouTube-Client-Version", "1.02");
        if let Some(visitor) = &watch.visitor_id {
            request = request.header("X-Goog-Visitor-Id", visitor);
        }
        let mut playback = serde_json::json!({ "html5Preference": "HTML5_PREF_WANTS" });
        if let Some(timestamp) = watch.signature_timestamp {
            playback["signatureTimestamp"] = timestamp.into();
        }
        let started = Instant::now();
        let response = request
            .json(&serde_json::json!({
                "videoId": context.video_id,
                "context": {
                    "client": {
                        "clientName": "VISIONOS",
                        "clientVersion": "1.02",
                        "deviceMake": "Apple",
                        "deviceModel": "RealityDevice17,1",
                        "osName": "visionOS",
                        "osVersion": "26.5.23O471",
                        "userAgent": USER_AGENT,
                        "hl": "en",
                        "timeZone": "UTC",
                        "utcOffsetMinutes": 0
                    }
                },
                "playbackContext": { "contentPlaybackContext": playback }
            }))
            .send()
            .await
            .map_err(|error| context.transport("player", &error))?;
        let bytes = document(response, context, "player", started).await?;
        let player: Player = serde_json::from_slice(&bytes).map_err(|error| {
            log::debug!(
                "youtube.player.decode_failed {context} category={:?} line={} column={} body_bytes={}",
                error.classify(), error.line(), error.column(), bytes.len()
            );
            BAD_RESPONSE
        })?;
        if log::log_enabled!(log::Level::Debug) {
            player.log_response(context);
        }
        Ok(player)
    }

    async fn player_script(
        &self,
        request: Request<'_>,
        player: &Player,
        watch: &WatchContext,
    ) -> Result<String, ResolveError> {
        let asset = player
            .assets
            .as_ref()
            .and_then(|assets| assets.js.as_deref())
            .and_then(player_script_url);
        let source = if asset.is_some() { "player" } else { "watch" };
        let url = asset.or_else(|| watch.script_url.clone()).ok_or_else(|| {
            log::debug!("youtube.script.missing {request}");
            ResolveError::Upstream("youtube_solver_failed")
        })?;
        log::debug!(
            "youtube.script.selected {request} source={source} player_revision={}",
            diagnostics::player_revision(&url)
        );
        let started = Instant::now();
        let response = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|error| request.transport("script", &error))?;
        let script = document(response, request, "script", started).await?;
        String::from_utf8(script).map_err(|_| {
            log::debug!("youtube.script.decode_failed {request} reason=invalid_utf8");
            BAD_RESPONSE
        })
    }

    async fn open(
        &self,
        request: Request<'_>,
        format: AudioFormat,
    ) -> Result<AudioStream, ResolveError> {
        let watch = self.watch(request).await?;
        let player = self.player(request, &watch).await?;
        let formats = player.audio_formats(request.video_id, format)?;
        let eligible = formats.len();
        let candidates = formats
            .into_iter()
            .filter_map(|(format, mime)| {
                let itag = format.itag.as_ref().and_then(serde_json::Value::as_u64);
                match AudioTarget::parse(format) {
                    Ok(target) => Some(Candidate { target, mime, itag, bitrate: format.bitrate }),
                    Err(reason) => {
                        log::debug!("youtube.audio.candidate_rejected {request} itag={itag:?} reason={reason}");
                        None
                    }
                }
            })
            .take(3)
            .collect::<Vec<_>>();
        log::debug!(
            "youtube.audio.candidates {request} format={format:?} eligible={eligible} selected={}",
            candidates.len()
        );
        let mut solved = None;
        let mut failure = None;
        for (index, candidate) in candidates.iter().enumerate() {
            let attempt = index + 1;
            let target = &candidate.target;
            log::debug!(
                "youtube.audio.attempt {request} attempt={attempt} itag={:?} bitrate={:?} container={} needs_signature={} needs_n={}",
                candidate.itag,
                candidate.bitrate,
                candidate.mime.essence_str(),
                target.signature.is_some(),
                target.throttle.is_some()
            );
            let url = if target.requires_solver() {
                if solved.is_none() {
                    solved = Some(
                        self.solve_candidates(request, &player, &watch, &candidates)
                            .await,
                    );
                }
                match solved.as_ref().expect("solver attempted") {
                    Ok(solved) => target.solved_url(solved).map_err(|reason| {
                        log::debug!("youtube.audio.challenge_failed {request} attempt={attempt} reason={reason}");
                        ResolveError::Upstream("youtube_solver_failed")
                    }),
                    Err(error) => Err(ResolveError::Upstream(error.code())),
                }
            } else {
                Ok(target.url.clone())
            };
            let opened = match url {
                Ok(url) => {
                    self.open_media(request, attempt, url, &candidate.mime)
                        .await
                }
                Err(error) => Err(error),
            };
            match opened {
                Ok(audio) => {
                    log::debug!(
                        "youtube.audio.opened {request} attempt={attempt} itag={:?} solver_used={}",
                        candidate.itag,
                        solved.is_some()
                    );
                    return Ok(audio);
                }
                Err(error) => {
                    log::debug!(
                        "youtube.audio.attempt_failed {request} attempt={attempt} itag={:?} error={}",
                        candidate.itag,
                        error.code()
                    );
                    failure.get_or_insert(error);
                }
            }
        }
        Err(failure.unwrap_or(NO_AUDIO))
    }

    async fn solve_candidates(
        &self,
        request: Request<'_>,
        player: &Player,
        watch: &WatchContext,
        candidates: &[Candidate],
    ) -> Result<Solved, ResolveError> {
        let signatures = candidates
            .iter()
            .filter_map(|candidate| {
                candidate
                    .target
                    .signature
                    .as_ref()
                    .map(|sig| sig.challenge.clone())
            })
            .collect();
        let throttles = candidates
            .iter()
            .filter_map(|candidate| candidate.target.throttle.clone())
            .collect();
        let script = self.player_script(request, player, watch).await?;
        self.solver
            .solve(request.id, script, signatures, throttles)
            .await
    }

    async fn open_media(
        &self,
        request: Request<'_>,
        attempt: usize,
        url: Url,
        mime: &mime::Mime,
    ) -> Result<AudioStream, ResolveError> {
        log::debug!(
            "youtube.cdn.request {request} attempt={attempt} host={} expires_in_secs={:?} po_token_present={}",
            url.host_str().unwrap_or("-"),
            diagnostics::url_lifetime_secs(&url),
            url.query_pairs().any(|(key, _)| key == "pot")
        );
        let started = Instant::now();
        let mut response = tokio::time::timeout(REQUEST_TIMEOUT, self.media.get(url).send())
            .await
            .map_err(|_| {
                log::debug!("youtube.cdn.failed {request} attempt={attempt} reason=open_timeout");
                UNAVAILABLE
            })?
            .map_err(|error| {
                log::debug!(
                    "youtube.cdn.failed {request} attempt={attempt} reason={}",
                    diagnostics::transport_reason(&error)
                );
                UNAVAILABLE
            })?;
        let status = response.status();
        log::debug!(
            "youtube.cdn.response {request} attempt={attempt} status={} host={} bytes={:?} retry_after_secs={:?} elapsed_ms={}",
            status.as_u16(),
            response.url().host_str().unwrap_or("-"),
            response.content_length(),
            diagnostics::retry_after_secs(&response),
            started.elapsed().as_millis()
        );
        if let Err(error) = check_status(status) {
            if log::log_enabled!(log::Level::Debug) {
                let reason = diagnostics::response_reason(&mut response).await;
                log::debug!(
                    "youtube.cdn.rejected {request} attempt={attempt} status={} reason={reason}",
                    status.as_u16()
                );
            }
            return Err(error);
        }
        if status != StatusCode::OK || response.headers().contains_key(http::header::CONTENT_RANGE)
        {
            log::debug!(
                "youtube.cdn.invalid_response {request} attempt={attempt} reason=partial_or_unexpected_status"
            );
            return Err(BAD_RESPONSE);
        }
        if let Some(content_type) = response.headers().get(http::header::CONTENT_TYPE) {
            let upstream_mime = content_type
                .to_str()
                .ok()
                .and_then(|value| value.parse::<mime::Mime>().ok())
                .ok_or_else(|| {
                    log::debug!("youtube.cdn.invalid_response {request} attempt={attempt} reason=invalid_content_type");
                    BAD_RESPONSE
                })?;
            if upstream_mime.essence_str() != mime.essence_str()
                && upstream_mime != mime::APPLICATION_OCTET_STREAM
            {
                log::debug!(
                    "youtube.cdn.invalid_response {request} attempt={attempt} reason=unexpected_content_type"
                );
                return Err(BAD_RESPONSE);
            }
        }

        let length = response.content_length();
        let request_id = request.id;
        let chunks = response.bytes_stream().map_err(move |error| {
            log::debug!(
                "youtube.cdn.read_failed request_id={request_id} attempt={attempt} reason={}",
                diagnostics::transport_reason(&error)
            );
            std::io::Error::other(error.without_url())
        });
        let mime = mime.essence_str().parse().map_err(|_| BAD_RESPONSE)?;
        Ok(AudioStream::new(mime, length, chunks))
    }
}

impl Default for YouTube {
    fn default() -> Self {
        Self::new()
    }
}

impl Provider for YouTube {
    fn source(&self) -> &'static str {
        "youtube"
    }

    fn search<'a>(
        &'a self,
        query: &'a volna_core::SearchQuery,
        _: Option<&'a HeaderValue>,
    ) -> volna_core::SearchFuture<'a> {
        Box::pin(self.discover(query))
    }

    fn album<'a>(
        &'a self,
        url: &'a Url,
        _: Option<&'a HeaderValue>,
    ) -> volna_core::AlbumFuture<'a> {
        Box::pin(self.resolve_album(url))
    }

    fn playlist<'a>(
        &'a self,
        url: &'a Url,
        _: Option<&'a HeaderValue>,
    ) -> volna_core::PlaylistFuture<'a> {
        Box::pin(self.resolve_playlist(url))
    }

    fn supports(&self, url: &Url) -> bool {
        link::supports(url)
    }

    fn metadata_url(&self, url: &Url) -> Result<Option<Url>, ResolveError> {
        let id = link::video_id(url)?;
        let mut canonical = Url::parse("https://youtu.be").expect("constant YouTube URL");
        canonical.set_path(&id);
        Ok(Some(canonical))
    }

    fn metadata<'a>(
        &'a self,
        url: &'a Url,
        _credential: Option<&'a HeaderValue>,
    ) -> MetadataFuture<'a> {
        Box::pin(async move {
            let id = link::video_id(url)?;
            let request = Request::start(&id, "metadata");
            let result = async {
                let watch = self.watch(request).await?;
                self.player(request, &watch).await?.metadata(&id)
            }
            .await;
            request.finish(result)
        })
    }

    fn open_audio<'a>(
        &'a self,
        url: &'a Url,
        credential: Option<&'a HeaderValue>,
    ) -> OpenAudioFuture<'a> {
        self.open_audio_as(url, credential, AudioFormat::Original)
    }

    fn open_audio_as<'a>(
        &'a self,
        url: &'a Url,
        _credential: Option<&'a HeaderValue>,
        format: AudioFormat,
    ) -> OpenAudioFuture<'a> {
        Box::pin(async move {
            let id = link::video_id(url)?;
            let request = Request::start(&id, "audio");
            request.finish(self.open(request, format).await)
        })
    }
}

fn build_client(
    allowed: fn(&Url) -> bool,
    timeout: Option<Duration>,
    route: &volna_core::OutboundRoute,
) -> reqwest::Result<Client> {
    let builder = route
        .apply(Client::builder())
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(5))
        .read_timeout(REQUEST_TIMEOUT)
        .redirect(Policy::custom(move |attempt| {
            if attempt.previous().len() >= 5 || !allowed(attempt.url()) {
                attempt.error("YouTube redirect target is not allowed")
            } else {
                attempt.follow()
            }
        }));
    let builder = match timeout {
        Some(timeout) => builder.timeout(timeout),
        None => builder,
    };
    builder.build()
}

fn secure_url(url: &Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url.fragment().is_none()
}

fn allowed_document(url: &Url) -> bool {
    secure_url(url) && url.host_str() == Some("www.youtube.com")
}

fn allowed_media(url: &Url) -> bool {
    secure_url(url)
        && url.path() == "/videoplayback"
        && url
            .host_str()
            .is_some_and(|host| host == "googlevideo.com" || host.ends_with(".googlevideo.com"))
}

fn player_script_url(path: &str) -> Option<Url> {
    let origin = Url::parse(WEB).expect("constant YouTube URL");
    let url = origin.join(path).ok()?;
    (allowed_document(&url)
        && url.path().starts_with("/s/player/")
        && url.path().ends_with(".js")
        && url.query().is_none())
    .then_some(url)
}

fn initial_data(html: &str) -> Result<serde_json::Value, ResolveError> {
    let data = html
        .split_once("var ytInitialData =")
        .or_else(|| html.split_once(r#"window["ytInitialData"] ="#))
        .map(|(_, data)| data.trim_start())
        .ok_or(BAD_RESPONSE)?;
    serde_json::Deserializer::from_str(data)
        .into_iter::<serde_json::Value>()
        .next()
        .and_then(Result::ok)
        .ok_or(BAD_RESPONSE)
}

async fn document(
    mut response: Response,
    request: Request<'_>,
    stage: &'static str,
    started: Instant,
) -> Result<Vec<u8>, ResolveError> {
    request.http(stage, &response, started);
    if let Err(error) = check_status(response.status()) {
        if log::log_enabled!(log::Level::Debug) {
            let reason = diagnostics::response_reason(&mut response).await;
            log::debug!(
                "youtube.upstream.rejected {request} stage={stage} status={} reason={reason}",
                response.status().as_u16()
            );
        }
        return Err(error);
    }
    if response
        .content_length()
        .is_some_and(|length| length > DOCUMENT_LIMIT as u64)
    {
        log::debug!("youtube.upstream.failed {request} stage={stage} reason=document_too_large");
        return Err(BAD_RESPONSE);
    }

    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| request.transport(stage, &error))?
    {
        if chunk.len() > DOCUMENT_LIMIT - body.len() {
            log::debug!(
                "youtube.upstream.failed {request} stage={stage} reason=document_too_large"
            );
            return Err(BAD_RESPONSE);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

struct Candidate {
    target: AudioTarget,
    mime: mime::Mime,
    itag: Option<u64>,
    bitrate: Option<u64>,
}

struct Signature {
    challenge: String,
    parameter: String,
}

struct AudioTarget {
    url: Url,
    signature: Option<Signature>,
    throttle: Option<String>,
}

impl AudioTarget {
    fn parse(format: &Format) -> Result<Self, &'static str> {
        let (url, signature) = match &format.url {
            Some(url) => (Url::parse(url).map_err(|_| "invalid_url")?, None),
            None => {
                let cipher = format
                    .signature_cipher
                    .as_ref()
                    .or(format.cipher.as_ref())
                    .ok_or("missing_url")?;
                let (url, signature) = parse_cipher(cipher).map_err(|_| "invalid_cipher")?;
                (url, Some(signature))
            }
        };
        if !allowed_media(&url) {
            return Err("untrusted_destination");
        }
        let throttle = url
            .query_pairs()
            .find_map(|(key, value)| (key == "n").then(|| value.into_owned()));
        Ok(Self {
            url,
            signature,
            throttle,
        })
    }

    fn requires_solver(&self) -> bool {
        self.signature.is_some() || self.throttle.is_some()
    }

    fn solved_url(&self, solved: &Solved) -> Result<Url, &'static str> {
        let mut url = self.url.clone();
        if let Some(signature) = &self.signature {
            let value = solved
                .signatures
                .get(&signature.challenge)
                .ok_or("missing_signature")?;
            url.query_pairs_mut()
                .append_pair(&signature.parameter, value);
        }
        if let Some(throttle) = &self.throttle {
            let value = solved.throttles.get(throttle).ok_or("missing_n")?;
            replace_throttle(&mut url, value);
        }
        Ok(url)
    }
}

fn parse_cipher(cipher: &str) -> Result<(Url, Signature), ResolveError> {
    let mut url = None;
    let mut challenge = None;
    let mut parameter = "signature".into();
    for (key, value) in url::form_urlencoded::parse(cipher.as_bytes()) {
        match key.as_ref() {
            "url" => url = Url::parse(&value).ok(),
            "s" => challenge = Some(value.into_owned()),
            "sp" => parameter = value.into_owned(),
            _ => {}
        }
    }
    let url = url.ok_or(BAD_RESPONSE)?;
    let challenge = challenge
        .filter(|value| !value.is_empty())
        .ok_or(BAD_RESPONSE)?;
    if !matches!(parameter.as_str(), "sig" | "signature") {
        return Err(BAD_RESPONSE);
    }
    Ok((
        url,
        Signature {
            challenge,
            parameter,
        },
    ))
}

fn replace_throttle(url: &mut Url, solved: &str) {
    // Preserve the original encoding of all other fields in the signed URL.
    let replacement: String = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("n", solved)
        .finish();
    let query = url
        .query()
        .unwrap_or_default()
        .split('&')
        .map(|pair| {
            if url::form_urlencoded::parse(pair.as_bytes())
                .next()
                .is_some_and(|(key, _)| key == "n")
            {
                replacement.as_str()
            } else {
                pair
            }
        })
        .collect::<Vec<_>>()
        .join("&");
    url.set_query(Some(&query));
}

#[cfg(test)]
mod tests {
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn selected_proxy_routes_documents_short_links_challenges_and_media() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
            time::timeout,
        };
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let route = format!("http://user:secret@{}", proxy.local_addr().unwrap())
            .parse()
            .unwrap();
        let server = tokio::spawn(async move {
            for host in [
                "www.youtube.com",
                "youtu.be",
                "www.youtube.com",
                "r1.googlevideo.com",
            ] {
                let (mut socket, _) = proxy.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    request.push(socket.read_u8().await.unwrap());
                }
                let request = String::from_utf8(request).unwrap().to_ascii_lowercase();
                assert!(request.starts_with(&format!("connect {host}:443 http/1.1")));
                assert!(request.contains("proxy-authorization: basic "));
                socket
                    .write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n")
                    .await
                    .unwrap();
            }
        });
        let provider = super::YouTube::with_transport(&route).unwrap();
        for (http, url) in [
            (&provider.http, "https://www.youtube.com/watch?v=fixture"),
            (&provider.http, "https://youtu.be/fixture"),
            (
                &provider.http,
                "https://www.youtube.com/s/player/fixture/base.js",
            ),
            (&provider.media, "https://r1.googlevideo.com/videoplayback"),
        ] {
            let error = timeout(std::time::Duration::from_secs(3), http.get(url).send())
                .await
                .unwrap()
                .unwrap_err();
            assert_eq!(volna_core::transport_failure_reason(&error), "proxy_auth");
        }
        timeout(std::time::Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap();
    }

    use super::*;
    use volna_core::Providers;

    #[test]
    fn uses_video_id_for_the_shared_cache_identity() {
        let mut providers = Providers::default();
        providers.register(YouTube::new());
        let headers = http::HeaderMap::new();
        let identity = |url| {
            providers
                .metadata_identity(url, &headers)
                .expect("identity")
        };
        let first = identity("https://www.youtube.com/watch?v=aqz-KE-bpKQ&list=ignored");
        let short = identity("https://youtu.be/aqz-KE-bpKQ?t=10");
        let music = identity("https://music.youtube.com/watch?v=aqz-KE-bpKQ");
        let second = identity("https://www.youtube.com/watch?v=jNQXAC9IVRw");
        assert_eq!(first.url(), short.url());
        assert_eq!(first.url(), music.url());
        assert_ne!(first.url(), second.url());
    }

    #[test]
    fn rejects_ambiguous_and_nonvideo_urls() {
        for input in [
            "https://youtube.com/watch?v=aqz-KE-bpKQ&v=jNQXAC9IVRw",
            "https://youtube.com/playlist?list=PL0",
            "https://youtu.be//aqz-KE-bpKQ",
            "https://youtu.be/aqz-KE-bpKQ/more",
        ] {
            let url = Url::parse(input).expect("fixture URL");
            assert!(link::video_id(&url).is_err(), "{input}");
        }
    }

    #[test]
    fn extracts_script_only_from_youtube_player_paths() {
        let html = r#"<script src="https://other.invalid/s/player/other/base.js"></script>
            <script>ytcfg.set({"VISITOR_DATA":"fixture-visitor","STS":20796,"PLAYER_JS_URL":"\/s\/player\/version\/base.js"});</script>"#;
        let watch = WatchContext::parse(html);
        assert!(
            watch
                .visitor_id
                .is_some_and(|visitor| visitor.is_sensitive())
        );
        assert_eq!(watch.signature_timestamp, Some(20796));
        assert_eq!(
            watch.script_url.as_ref().map(Url::path),
            Some("/s/player/version/base.js")
        );
        assert!(player_script_url("//other.invalid/s/player/version/base.js").is_none());
        assert!(player_script_url("/api/other.js").is_none());
    }

    #[test]
    fn validates_media_urls_and_preserves_signed_query_encoding() {
        for input in [
            "http://sub.googlevideo.com/videoplayback",
            "https://sub.googlevideo.com:8443/videoplayback",
            "https://sub.googlevideo.com.evil.example/videoplayback",
            "https://user:pass@sub.googlevideo.com/videoplayback",
            "https://www.youtube.com/videoplayback",
        ] {
            assert!(
                !allowed_media(&Url::parse(input).expect("fixture URL")),
                "{input}"
            );
        }
        let cipher = "s=abc&sp=sig&url=https%3A%2F%2Fsub.googlevideo.com%2Fvideoplayback%3Fn%3Dold%26x%3D%252f%2B%2520";
        let (mut url, signature) = parse_cipher(cipher).expect("cipher");
        assert!(allowed_media(&url));
        assert_eq!(signature.parameter, "sig");
        assert_eq!(signature.challenge, "abc");
        replace_throttle(&mut url, "new+value");
        assert_eq!(url.query(), Some("n=new%2Bvalue&x=%2f+%20"));
    }

    #[test]
    fn selects_aac_for_m4a_even_when_the_best_format_is_webm() {
        let player: Player = serde_json::from_str(r#"{
            "playabilityStatus":{"status":"OK"},
            "videoDetails":{"videoId":"aqz-KE-bpKQ","title":"Example"},
            "streamingData":{"adaptiveFormats":[
                {"itag":251,"mimeType":"audio/webm; codecs=\"opus\"","url":"https://example.invalid","bitrate":150000},
                {"itag":777,"mimeType":"audio/mp4; codecs=\"alac\"","url":"https://example.invalid","bitrate":140000},
                {"itag":140,"mimeType":"audio/mp4; codecs=\"mp4a.40.2\"","url":"https://example.invalid","bitrate":128000}
            ]}
        }"#).expect("fixture player");
        let original = player
            .audio_formats("aqz-KE-bpKQ", AudioFormat::Original)
            .expect("audio");
        assert_eq!(original[0].0.itag, Some(serde_json::json!(251)));
        let m4a = player
            .audio_formats("aqz-KE-bpKQ", AudioFormat::M4a)
            .expect("M4A audio");
        assert_eq!(m4a.len(), 1);
        assert_eq!(m4a[0].0.itag, Some(serde_json::json!(140)));
        assert!(matches!(
            player.audio_formats("aqz-KE-bpKQ", AudioFormat::Flac),
            Err(ResolveError::AudioFormatUnavailable)
        ));
    }

    #[test]
    fn selects_only_eligible_audio_and_normalizes_metadata() {
        let player: Player = serde_json::from_str(r#"{
            "playabilityStatus":{"status":"OK"},
            "videoDetails":{
                "videoId":"aqz-KE-bpKQ","title":"Example","author":"Uploader",
                "lengthSeconds":"60","thumbnail":{"thumbnails":[
                    {"url":"https://i.ytimg.com/vi/aqz-KE-bpKQ/default.jpg","width":120},
                    {"url":"https://other.invalid/image.jpg","width":800}
                ]}
            },
            "streamingData":{"adaptiveFormats":[
                {"mimeType":"video/mp4","url":"https://example.invalid","bitrate":800000},
                {"mimeType":"audio/mp4","url":"https://example.invalid","bitrate":350000,
                    "drmFamilies":["WIDEVINE"]},
                {"mimeType":"audio/mp4","url":"https://example.invalid","bitrate":300000,
                    "audioTrack":{"audioIsDefault":false}},
                {"mimeType":"audio/webm; codecs=\"opus\"","signatureCipher":"s=abc","bitrate":128000}
            ]}
        }"#).expect("fixture player");
        let metadata = player.metadata("aqz-KE-bpKQ").expect("metadata");
        assert_eq!(metadata.source, "youtube");
        assert_eq!(metadata.duration_ms, Some(60_000));
        assert_eq!(
            metadata.artwork_url.as_deref(),
            Some("https://i.ytimg.com/vi/aqz-KE-bpKQ/default.jpg")
        );
        assert!(player.metadata("jNQXAC9IVRw").is_err());
        let formats = player
            .audio_formats("aqz-KE-bpKQ", AudioFormat::Original)
            .expect("audio formats");
        assert_eq!(formats.len(), 2);
        assert_eq!(formats[0].1.essence_str(), "audio/webm");
    }
}
