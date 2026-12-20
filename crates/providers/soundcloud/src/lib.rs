//! SoundCloud adapter for Volna.
//!
//! A caller passes a track or set link. The adapter asks the SoundCloud API for
//! metadata, and can open individual track audio. The public client
//! id is read from the website and sent only to the API origin.

mod audio;
mod client_id;
mod error;
mod host;
mod link;
mod playlist;
mod profile;
mod search;
mod short;
mod track;
mod upstream;

#[cfg(test)]
mod fixture;

use std::sync::Mutex;

use http::HeaderValue;
use url::Url;
use volna_core::{AudioStream, MetadataFuture, OpenAudioFuture, Provider, loggable_url};

use crate::audio::Resolved;
use crate::error::Failure;
use crate::link::Target;
use crate::track::track_from_payload;
use crate::upstream::{build_api, build_media, build_short, build_web, fetch_api, resolve_url};

fn is_soundcloud_host(host: &str) -> bool {
    link::classify_host(host).is_some()
}

/// SoundCloud adapter.
///
/// The HTTP clients are reused across requests. `api` is the only client
/// that sends the public client id, and only to the API origin. `media` fetches
/// playlists and audio without that id. `short` expands short links without
/// following an off-site redirect. The id is cached on this value; it is
/// not a listener token and is not stored in a shared cache.
pub struct SoundCloud {
    api: reqwest::Client,
    web: reqwest::Client,
    media: reqwest::Client,
    short: reqwest::Client,
    api_base: Url,
    web_base: Url,
    cached_id: Mutex<Option<String>>,
}

impl SoundCloud {
    /// Builds an adapter for the public SoundCloud API and website.
    pub fn new() -> Self {
        Self::with_transport(&volna_core::OutboundRoute::default())
            .expect("SoundCloud HTTP clients build")
    }

    /// Builds pooled clients using the selected outbound route.
    pub fn with_transport(route: &volna_core::OutboundRoute) -> reqwest::Result<Self> {
        let api_base =
            Url::parse("https://api-v2.soundcloud.com").expect("SoundCloud API origin is valid");
        let web_base = Url::parse("https://soundcloud.com").expect("SoundCloud website is valid");
        Self::with_origins_and_transport(api_base, web_base, route)
    }

    #[cfg(test)]
    pub(crate) fn with_origins(api_base: Url, web_base: Url) -> Self {
        Self::with_origins_and_transport(api_base, web_base, &volna_core::OutboundRoute::default())
            .expect("SoundCloud HTTP clients build")
    }

    fn with_origins_and_transport(
        api_base: Url,
        web_base: Url,
        route: &volna_core::OutboundRoute,
    ) -> reqwest::Result<Self> {
        let api = build_api(&api_base, route)?;
        let web = build_web(&web_base, route)?;
        let media = build_media(&api_base, route)?;
        let short = build_short(route)?;
        Ok(Self {
            api,
            web,
            media,
            short,
            api_base,
            web_base,
            cached_id: Mutex::new(None),
        })
    }

    async fn resolve(&self, url: &Url) -> Result<Resolved, Failure> {
        let canonical = self.canonical_url(url).await?;
        let target = Target::parse(&canonical)?;
        let started = Url::parse(&target.page)
            .map(|page| loggable_url(&page))
            .unwrap_or_else(|_| loggable_url(url));
        log::debug!("soundcloud.resolve.started url={started}");
        let Self {
            api,
            web,
            api_base,
            web_base,
            cached_id,
            ..
        } = self;
        // The origin and page are copied so the request can be built while the
        // clients stay borrowed for the call.
        let origin = api_base.clone();
        let page = target.page.clone();
        let bytes = fetch_api(api, api_base, web, web_base, cached_id, move |id| {
            resolve_url(&origin, &page, id)
        })
        .await?;
        let track = track_from_payload(&bytes, api_base)?;
        let duration = track
            .metadata
            .duration_ms
            .map(|ms| ms.to_string())
            .unwrap_or_else(|| "-".into());
        log::info!(
            "soundcloud.track.resolved id={} duration_ms={duration} candidates={} title={}",
            track.metadata.id,
            track.candidates.len(),
            track.metadata.title
        );
        Ok(Resolved {
            track,
            secret: target.secret,
        })
    }

    async fn open(&self, url: &Url) -> Result<AudioStream, Failure> {
        let resolved = self.resolve(url).await?;
        self.open_resolved(resolved).await
    }
}

impl Default for SoundCloud {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for SoundCloud {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SoundCloud")
            .field("api", &self.api_base)
            .field("web", &self.web_base)
            .finish_non_exhaustive()
    }
}

impl Provider for SoundCloud {
    fn source(&self) -> &'static str {
        "soundcloud"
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
        Box::pin(async move {
            let canonical = self
                .canonical_url(url)
                .await
                .map_err(Failure::into_resolve)?;
            self.resolve_set(&canonical)
                .await
                .map_err(Failure::into_resolve)?
                .map(|(name, tracks)| {
                    Ok(volna_core::Album {
                        name,
                        tracks: tracks
                            .into_iter()
                            .map(search::track_result)
                            .collect::<Result<_, _>>()
                            .map_err(Failure::into_resolve)?,
                    })
                })
                .transpose()
        })
    }

    fn playlist<'a>(
        &'a self,
        url: &'a Url,
        _: Option<&'a HeaderValue>,
    ) -> volna_core::PlaylistFuture<'a> {
        Box::pin(async move {
            let canonical = self
                .canonical_url(url)
                .await
                .map_err(Failure::into_resolve)?;
            if let Some(tracks) = self
                .resolve_profile(&canonical)
                .await
                .map_err(Failure::into_resolve)?
            {
                return Ok(Some(tracks));
            }
            self.resolve_playlist(&canonical)
                .await
                .map_err(Failure::into_resolve)
        })
    }

    fn supports(&self, url: &Url) -> bool {
        url.host_str().is_some_and(is_soundcloud_host)
    }

    fn metadata<'a>(
        &'a self,
        url: &'a Url,
        _credential: Option<&'a HeaderValue>,
    ) -> MetadataFuture<'a> {
        Box::pin(async move {
            self.resolve(url)
                .await
                .map(|resolved| resolved.track.metadata)
                .map_err(Failure::into_resolve)
        })
    }

    fn open_audio<'a>(
        &'a self,
        url: &'a Url,
        _credential: Option<&'a HeaderValue>,
    ) -> OpenAudioFuture<'a> {
        Box::pin(async move { self.open(url).await.map_err(Failure::into_resolve) })
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use futures_util::StreamExt;
    use tokio::time::timeout;
    use url::Url;
    use volna_core::{AudioStream, Provider, ResolveError};

    use super::SoundCloud;
    use crate::fixture::{Hit, Reply, serve};

    const CLIENT_ID: &str = "0123456789abcdef0123456789abcdef";
    const HTML: &str = r#"<html><script src="https://evil.example/no.js"></script><script src="/assets/app.js"></script></html>"#;
    const SCRIPT: &str = r#"client_id:"0123456789abcdef0123456789abcdef""#;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn proxy_routes_web_script_catalog_and_audio_without_direct_fallback() {
        let upstream = Url::parse("http://127.0.0.1:1").unwrap();
        let fixture_origin = upstream.clone();
        let (proxy, hits) = serve(move |_, path, _| match path {
            "/" => Reply::body(200, "text/html", HTML),
            "/assets/app.js" => Reply::body(200, "text/javascript", SCRIPT),
            "/resolve" => Reply::body(200, "application/json", stream_track(&fixture_origin)),
            "/media/full" => Reply::body(
                200,
                "application/json",
                format!(r#"{{"url":"{}"}}"#, endpoint(&fixture_origin, "/file.mp3")),
            ),
            "/file.mp3" => Reply::body(200, "audio/mpeg", b"fixture audio"),
            other => panic!("unexpected proxy request {other}"),
        })
        .await;
        let route = format!("http://user:secret@{}", proxy.authority())
            .parse()
            .unwrap();
        let provider =
            SoundCloud::with_origins_and_transport(upstream.clone(), upstream, &route).unwrap();
        let link = Url::parse("https://soundcloud.com/artist/track").unwrap();
        let audio = timeout(Duration::from_secs(3), provider.open_audio(&link, None))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(collect(audio).await, b"fixture audio");
        let hits = hits.lock().unwrap();
        assert_eq!(hits.len(), 5);
        for hit in hits.iter() {
            assert!(hit.request.starts_with("GET http://127.0.0.1:1/"));
            assert!(
                hit.request
                    .to_ascii_lowercase()
                    .contains("proxy-authorization: basic ")
            );
        }
    }

    #[test]
    fn recognizes_soundcloud_hosts() {
        let provider = SoundCloud::new();
        let cases = [
            ("https://soundcloud.com/artist/track", true),
            ("https://www.soundcloud.com/artist/track", true),
            ("https://m.soundcloud.com/artist/track", true),
            ("https://on.soundcloud.com/abc", true),
            ("https://snd.sc/abc", true),
            ("https://www.snd.sc/abc", true),
            ("https://api.soundcloud.com/tracks/20", true),
            ("https://api-v2.soundcloud.com/tracks/20", true),
            (
                "https://w.soundcloud.com/player/?url=https%3A%2F%2Fsoundcloud.com%2Fa%2Fb",
                true,
            ),
            ("https://soundcloud.com.evil/artist/track", false),
            ("https://notsoundcloud.com/artist/track", false),
            ("https://music.yandex.ru/track/2", false),
        ];
        for (input, expected) in cases {
            let url = Url::parse(input).expect("fixture url");
            assert_eq!(provider.supports(&url), expected, "{input}");
        }
    }

    #[tokio::test]
    async fn loads_a_track_without_putting_the_client_id_on_another_host() {
        let (origin, hits) = serve(|_origin, path, query| match path {
            "/" => Reply::body(200, "text/html", HTML),
            "/assets/app.js" => Reply::body(200, "text/javascript", SCRIPT),
            "/resolve" => {
                assert!(query.contains(&format!("client_id={CLIENT_ID}")));
                assert!(query.contains("soundcloud.com%2Fartist%2Ftrack"));
                Reply::body(200, "application/json", TRACK)
            }
            other => panic!("unexpected request {other}"),
        })
        .await;
        let provider = SoundCloud::with_origins(origin.clone(), origin);
        let url = Url::parse("https://soundcloud.com/artist/track#part").expect("link");
        let metadata = provider.metadata(&url, None).await.expect("metadata");

        assert_eq!(metadata.id, "20");
        assert_eq!(metadata.source, "soundcloud");
        assert_eq!(metadata.title, "Night Tide");
        assert_eq!(metadata.artist.as_deref(), Some("Harbor"));
        assert_eq!(metadata.duration_ms, Some(185_000));
        assert_eq!(
            metadata.artwork_url.as_deref(),
            Some("https://i1.sndcdn.com/artworks-000067273316-smsiqx-t500x500.jpg")
        );
        let paths = paths(&hits);
        assert!(paths.contains(&"/".to_owned()));
        assert!(paths.contains(&"/assets/app.js".to_owned()));
        assert!(paths.contains(&"/resolve".to_owned()));
        assert!(!paths.iter().any(|path| path.contains("evil")));
    }

    #[tokio::test]
    async fn a_set_is_rejected_before_any_request() {
        let (origin, hits) = serve(|_, path, _| panic!("unexpected request {path}")).await;
        let provider = SoundCloud::with_origins(origin.clone(), origin);
        let url = Url::parse("https://soundcloud.com/artist/sets/ep").expect("set");
        let err = provider.metadata(&url, None).await.expect_err("set");
        assert!(matches!(
            err,
            ResolveError::UnsupportedPath("soundcloud_unsupported_path")
        ));
        assert!(hits.lock().expect("hits").is_empty());
    }

    #[tokio::test]
    async fn a_playlist_payload_is_not_a_track() {
        let err = fetch_status(200, r#"{"kind":"playlist","id":1,"title":"EP"}"#).await;
        assert!(matches!(
            err,
            ResolveError::UnsupportedPath("soundcloud_unsupported_path")
        ));
    }

    #[tokio::test]
    async fn reports_a_missing_track() {
        let err = fetch_status(404, r#"{"error":"not found"}"#).await;
        assert!(matches!(
            err,
            ResolveError::NotFound("soundcloud_not_found")
        ));
    }

    #[tokio::test]
    async fn reports_an_unreadable_payload() {
        let err = fetch_status(200, "not-json").await;
        assert!(matches!(
            err,
            ResolveError::Upstream("soundcloud_bad_response")
        ));
    }

    #[tokio::test]
    async fn refreshes_the_client_id_after_it_is_rejected() {
        let resolves = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&resolves);
        let (origin, _) = serve(move |_origin, path, _query| match path {
            "/" => Reply::body(200, "text/html", HTML),
            "/assets/app.js" => Reply::body(200, "text/javascript", SCRIPT),
            "/resolve" => {
                if count.fetch_add(1, Ordering::SeqCst) == 0 {
                    Reply::body(401, "application/json", "{}")
                } else {
                    Reply::body(200, "application/json", TRACK)
                }
            }
            other => panic!("unexpected request {other}"),
        })
        .await;
        let provider = SoundCloud::with_origins(origin.clone(), origin);
        let url = Url::parse("https://soundcloud.com/artist/track").expect("link");
        let metadata = provider.metadata(&url, None).await.expect("metadata");
        assert_eq!(metadata.title, "Night Tide");
        assert_eq!(resolves.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn does_not_follow_a_redirect_off_the_api_origin() {
        let trap = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("trap");
        let trap_addr = trap.local_addr().expect("trap address");
        let location = format!("http://{trap_addr}/steal");
        let (origin, _) = serve(move |_origin, path, _query| match path {
            "/" => Reply::body(200, "text/html", HTML),
            "/assets/app.js" => Reply::body(200, "text/javascript", SCRIPT),
            "/resolve" => Reply::redirect(&location),
            other => panic!("unexpected request {other}"),
        })
        .await;
        let provider = SoundCloud::with_origins(origin.clone(), origin);
        let url = Url::parse("https://soundcloud.com/artist/track").expect("link");
        let err = provider.metadata(&url, None).await.expect_err("redirect");
        assert!(matches!(
            err,
            ResolveError::Upstream("soundcloud_unavailable")
        ));
        let followed = timeout(Duration::from_millis(200), trap.accept()).await;
        assert!(
            followed.is_err(),
            "client id request reached the redirect target"
        );
    }

    #[tokio::test]
    async fn streams_the_full_file_and_skips_the_playlist() {
        let (origin, hits) = serve(|origin, path, query| match path {
            "/" => Reply::body(200, "text/html", HTML),
            "/assets/app.js" => Reply::body(200, "text/javascript", SCRIPT),
            "/resolve" => Reply::body(200, "application/json", stream_track(origin)),
            "/media/full" => {
                assert!(query.contains(&format!("client_id={CLIENT_ID}")));
                assert!(query.contains("secret_token=s-8Pjrp"));
                let file = endpoint(origin, "/file.mp3");
                Reply::body(200, "application/json", format!(r#"{{"url":"{file}"}}"#))
            }
            "/file.mp3" => {
                assert!(!query.contains("client_id"), "{query}");
                assert!(!query.contains("secret_token"), "{query}");
                Reply::body(200, "audio/mpeg", "ID3fake")
            }
            other => panic!("unexpected request {other}"),
        })
        .await;
        let provider = SoundCloud::with_origins(origin.clone(), origin);
        let url = Url::parse("https://soundcloud.com/artist/track/s-8Pjrp").expect("link");
        let audio = provider.open_audio(&url, None).await.expect("audio");
        assert_eq!(audio.content_type().essence_str(), "audio/mpeg");
        assert_eq!(audio.content_length(), Some(7));
        assert_eq!(collect(audio).await, b"ID3fake");
        let paths = paths(&hits);
        assert!(paths.contains(&"/media/full".to_owned()));
        assert!(
            !paths
                .iter()
                .any(|path| path.contains("hls") || path.contains("preview"))
        );
    }

    #[tokio::test]
    async fn streams_hls_init_and_segments_in_order() {
        let (origin, _) = serve(|origin, path, _query| match path {
            "/" => Reply::body(200, "text/html", HTML),
            "/assets/app.js" => Reply::body(200, "text/javascript", SCRIPT),
            "/resolve" => Reply::body(200, "application/json", hls_track(origin)),
            "/media/hls" => {
                let playlist = endpoint(origin, "/playlist.m3u8");
                Reply::body(
                    200,
                    "application/json",
                    format!(r#"{{"url":"{playlist}"}}"#),
                )
            }
            "/playlist.m3u8" => Reply::body(200, "application/vnd.apple.mpegurl", PLAYLIST),
            "/init.mp4" => Reply::body(200, "audio/mp4", "INIT"),
            "/seg0.m4s" => Reply::body(200, "audio/mp4", "SEG0"),
            "/seg1.m4s" => Reply::body(200, "audio/mp4", "SEG1"),
            other => panic!("unexpected request {other}"),
        })
        .await;
        let provider = SoundCloud::with_origins(origin.clone(), origin);
        let url = Url::parse("https://soundcloud.com/artist/track").expect("link");
        let audio = provider.open_audio(&url, None).await.expect("audio");
        assert_eq!(audio.content_type().essence_str(), "audio/mp4");
        assert_eq!(audio.content_length(), None);
        assert_eq!(collect(audio).await, b"INITSEG0SEG1");
    }

    #[tokio::test]
    async fn does_not_request_a_foreign_file_address() {
        let (origin, hits) = serve(|_origin, path, _query| match path {
            "/" => Reply::body(200, "text/html", HTML),
            "/assets/app.js" => Reply::body(200, "text/javascript", SCRIPT),
            "/resolve" => Reply::body(200, "application/json", FOREIGN_TRACK),
            other => panic!("unexpected request {other}"),
        })
        .await;
        let provider = SoundCloud::with_origins(origin.clone(), origin);
        let url = Url::parse("https://soundcloud.com/artist/track").expect("link");
        let opened = timeout(Duration::from_secs(2), provider.open_audio(&url, None))
            .await
            .expect("foreign host was dialed");
        let err = match opened {
            Ok(_) => panic!("foreign file opened"),
            Err(err) => err,
        };
        assert!(matches!(
            err,
            ResolveError::NotFound("soundcloud_not_found")
        ));
        let paths = paths(&hits);
        assert!(paths.contains(&"/resolve".to_owned()));
        assert!(!paths.iter().any(|path| path.contains("steal")));
    }

    const TRACK: &str = r#"{
        "kind": "track",
        "id": 20,
        "title": "Night Tide",
        "duration": 185000,
        "artwork_url": "https://i1.sndcdn.com/artworks-000067273316-smsiqx-large.jpg",
        "user": {"username": "Uploader"},
        "publisher_metadata": {"artist": "Harbor"}
    }"#;

    fn endpoint(origin: &Url, path: &str) -> String {
        let mut url = origin.clone();
        url.set_path(path);
        url.set_query(None);
        url.set_fragment(None);
        url.to_string()
    }

    fn stream_track(origin: &Url) -> String {
        let preview = endpoint(origin, "/media/preview");
        let hls = endpoint(origin, "/media/hls");
        let full = endpoint(origin, "/media/full");
        format!(
            r#"{{
                "kind": "track",
                "id": 20,
                "title": "Night Tide",
                "duration": 185000,
                "media": {{"transcodings": [
                    {{"url": "{preview}", "preset": "mp3_320k", "snipped": true,
                      "format": {{"protocol": "progressive", "mime_type": "audio/mpeg"}}}},
                    {{"url": "{hls}", "preset": "aac_160k", "snipped": false,
                      "format": {{"protocol": "hls", "mime_type": "audio/mp4"}}}},
                    {{"url": "{full}", "preset": "mp3_128k", "snipped": false,
                      "format": {{"protocol": "progressive", "mime_type": "audio/mpeg"}}}}
                ]}}
            }}"#
        )
    }

    fn hls_track(origin: &Url) -> String {
        let hls = endpoint(origin, "/media/hls");
        format!(
            r#"{{
                "kind": "track",
                "id": 20,
                "title": "Night Tide",
                "duration": 185000,
                "media": {{"transcodings": [
                    {{"url": "{hls}", "preset": "aac_160k", "snipped": false,
                      "format": {{"protocol": "hls", "mime_type": "audio/mp4; codecs=\"mp4a.40.2\""}}}}
                ]}}
            }}"#
        )
    }

    const FOREIGN_TRACK: &str = r#"{
        "kind": "track",
        "id": 20,
        "title": "Night Tide",
        "media": {"transcodings": [
            {"url": "http://127.0.0.1:1/steal", "preset": "mp3_128k", "snipped": false,
             "format": {"protocol": "progressive", "mime_type": "audio/mpeg"}}
        ]}
    }"#;

    const PLAYLIST: &str = "#EXTM3U
#EXT-X-VERSION:7
#EXT-X-TARGETDURATION:10
#EXT-X-MAP:URI=\"init.mp4\"
#EXTINF:10,
seg0.m4s
#EXTINF:1,
seg1.m4s
#EXT-X-ENDLIST
";

    async fn fetch_status(status: u16, body: &str) -> ResolveError {
        let body = body.to_owned();
        let (origin, _) = serve(move |_origin, path, _query| match path {
            "/" => Reply::body(200, "text/html", HTML),
            "/assets/app.js" => Reply::body(200, "text/javascript", SCRIPT),
            "/resolve" => Reply::body(status, "application/json", &body),
            other => panic!("unexpected request {other}"),
        })
        .await;
        let provider = SoundCloud::with_origins(origin.clone(), origin);
        let url = Url::parse("https://soundcloud.com/artist/track").expect("link");
        provider.metadata(&url, None).await.expect_err("failure")
    }

    async fn collect(mut audio: AudioStream) -> Vec<u8> {
        let mut body = Vec::new();
        while let Some(chunk) = audio.next().await {
            body.extend_from_slice(&chunk.expect("chunk"));
        }
        body
    }

    fn paths(hits: &Arc<std::sync::Mutex<Vec<Hit>>>) -> Vec<String> {
        hits.lock()
            .expect("hits")
            .iter()
            .map(|hit| hit.path.clone())
            .collect()
    }
}
