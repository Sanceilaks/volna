//! Opens one track as an audio stream.
//!
//! A progressive file is one response with a known length. When the API only
//! offers HLS, `m3u8-rs` reads the playlist: the initialization section first,
//! then each media segment. Volna checks that every address stays on a
//! SoundCloud file host and reads those bytes in order. The client id is not
//! sent with the file.

use std::{collections::VecDeque, io, pin::Pin};

use bytes::Bytes;
use futures_util::{Stream, StreamExt, stream};
use http::{HeaderMap, HeaderValue, header::ACCEPT, header::CONTENT_TYPE, header::RANGE};
use m3u8_rs::{
    ByteRange, KeyMethod, MasterPlaylist, MediaPlaylist, MediaSegment, Playlist, VariantStream,
};
use mime::Mime;
use serde::Deserialize;
use url::Url;
use volna_core::AudioStream;

use crate::SoundCloud;
use crate::error::Failure;
use crate::track::{Candidate, Protocol, Track};
use crate::upstream::{
    PLAYLIST_LIMIT, PLAYLIST_TIMEOUT, fetch_api, log_media_status, media_destination, media_status,
    media_transport, read_limited,
};

/// Initialization section plus media segments. A longer list is not one track.
const MAX_PIECES: usize = 4096;

/// A resolved track together with the secret token from the caller's link.
pub(super) struct Resolved {
    pub(super) track: Track,
    pub(super) secret: Option<String>,
}

struct Piece {
    url: Url,
    range: Option<ByteRange>,
}

#[derive(Debug)]
enum Attempt {
    Missing,
    Preview,
    Encrypted,
    Failed(Failure),
}

impl Attempt {
    fn from_failure(err: Failure) -> Self {
        match err {
            Failure::NotFound => Self::Missing,
            other => Self::Failed(other),
        }
    }
}

impl SoundCloud {
    pub(super) async fn open_resolved(&self, resolved: Resolved) -> Result<AudioStream, Failure> {
        if resolved.track.candidates.is_empty() {
            if resolved.track.blocked {
                log::warn!("soundcloud.audio.failed reason=no_candidate blocked=true");
                return Err(Failure::Unavailable);
            }
            log::debug!("soundcloud.audio.failed reason=no_candidate blocked=false");
            return Err(Failure::NotFound);
        }

        let mut deferred = Vec::new();
        let mut encrypted = false;
        for (index, candidate) in resolved.track.candidates.iter().enumerate() {
            if candidate.preview {
                log::debug!(
                    "soundcloud.audio.deferred reason=preview protocol={}",
                    candidate.protocol.as_str()
                );
                deferred.push(index);
                continue;
            }
            match self
                .try_candidate(resolved.secret.as_deref(), candidate, false)
                .await
            {
                Ok(audio) => return Ok(audio),
                Err(Attempt::Missing) => log::debug!(
                    "soundcloud.audio.skipped reason=missing protocol={}",
                    candidate.protocol.as_str()
                ),
                Err(Attempt::Preview) => deferred.push(index),
                Err(Attempt::Encrypted) => encrypted = true,
                Err(Attempt::Failed(err)) => return Err(err),
            }
        }
        for index in deferred {
            let candidate = &resolved.track.candidates[index];
            match self
                .try_candidate(resolved.secret.as_deref(), candidate, true)
                .await
            {
                Ok(audio) => return Ok(audio),
                Err(Attempt::Missing | Attempt::Preview) => log::debug!(
                    "soundcloud.audio.skipped reason=missing protocol={}",
                    candidate.protocol.as_str()
                ),
                Err(Attempt::Encrypted) => encrypted = true,
                Err(Attempt::Failed(err)) => return Err(err),
            }
        }
        Err(if encrypted || resolved.track.blocked {
            Failure::Unavailable
        } else {
            Failure::NotFound
        })
    }

    async fn try_candidate(
        &self,
        secret: Option<&str>,
        candidate: &Candidate,
        accept_preview: bool,
    ) -> Result<AudioStream, Attempt> {
        log::debug!(
            "soundcloud.audio.trying protocol={} mime={} preview={}",
            candidate.protocol.as_str(),
            candidate.mime.essence_str(),
            candidate.preview
        );
        let located = self.locate(secret, candidate).await?;
        if !accept_preview && preview_location(&located) {
            return Err(Attempt::Preview);
        }
        match candidate.protocol {
            Protocol::Progressive => self.open_progressive(located, &candidate.mime).await,
            Protocol::Hls => self.open_hls(located, &candidate.mime).await,
        }
    }

    async fn locate(&self, secret: Option<&str>, candidate: &Candidate) -> Result<Url, Attempt> {
        let endpoint = candidate.endpoint.clone();
        let Self {
            api,
            web,
            api_base,
            web_base,
            cached_id,
            ..
        } = self;
        let bytes = fetch_api(api, api_base, web, web_base, cached_id, |id| {
            authorize(endpoint.clone(), id, secret)
        })
        .await
        .map_err(Attempt::from_failure)?;
        let location: Location = serde_json::from_slice(&bytes).map_err(|_| {
            log::warn!("soundcloud.audio.failed reason=location");
            Attempt::Failed(Failure::BadResponse)
        })?;
        let mut url = Url::parse(location.url.trim()).map_err(|_| {
            log::warn!("soundcloud.audio.failed reason=location");
            Attempt::Failed(Failure::BadResponse)
        })?;
        url.set_fragment(None);
        if media_destination(api_base, &url) {
            Ok(url)
        } else {
            log::warn!(
                "soundcloud.audio.failed reason=unexpected_host scheme={} host={}",
                url.scheme(),
                url.host_str().unwrap_or("-")
            );
            Err(Attempt::Failed(Failure::BadResponse))
        }
    }

    async fn open_progressive(&self, url: Url, fallback: &Mime) -> Result<AudioStream, Attempt> {
        let response = open_media(&self.media, url, None)
            .await
            .map_err(Attempt::from_failure)?;
        let status = response.status().as_u16();
        let mime = response_mime(response.headers(), fallback);
        let length = response.content_length();
        let length_field = length
            .map(|bytes| bytes.to_string())
            .unwrap_or_else(|| "-".into());
        log::info!(
            "soundcloud.audio.opened protocol=progressive mime={} length={length_field} status={status}",
            mime.essence_str()
        );
        let chunks = response.bytes_stream().map(audio_chunk);
        Ok(AudioStream::new(mime, length, chunks))
    }

    async fn open_hls(&self, playlist_url: Url, fallback: &Mime) -> Result<AudioStream, Attempt> {
        let mut pieces = VecDeque::from(self.hls_pieces(playlist_url).await?);
        log::debug!("soundcloud.audio.playlist pieces={}", pieces.len());
        let Some(first) = pieces.pop_front() else {
            return Err(Attempt::Missing);
        };
        let response = open_media(&self.media, first.url, first.range.as_ref())
            .await
            .map_err(Attempt::from_failure)?;
        let status = response.status().as_u16();
        let mime = response_mime(response.headers(), fallback);
        log::info!(
            "soundcloud.audio.opened protocol=hls mime={} status={status}",
            mime.essence_str()
        );
        // The segment reader outlives this call, so it keeps its own client handle.
        let current = Box::pin(response.bytes_stream());
        let chunks = segment_stream(self.media.clone(), pieces, current);
        Ok(AudioStream::new(mime, None, chunks))
    }

    async fn hls_pieces(&self, playlist_url: Url) -> Result<Vec<Piece>, Attempt> {
        let body = fetch_playlist(&self.media, playlist_url.clone()).await?;
        match parse_playlist(&body)? {
            Playlist::MasterPlaylist(master) => {
                let variant = best_variant(&master).ok_or(Attempt::Missing)?;
                let url = resolve_media(&self.api_base, &playlist_url, &variant.uri)?;
                let body = fetch_playlist(&self.media, url.clone()).await?;
                match parse_playlist(&body)? {
                    Playlist::MediaPlaylist(media) => media_pieces(&self.api_base, &url, &media),
                    Playlist::MasterPlaylist(_) => {
                        log::warn!("soundcloud.audio.failed reason=playlist");
                        Err(Attempt::Failed(Failure::BadResponse))
                    }
                }
            }
            Playlist::MediaPlaylist(media) => media_pieces(&self.api_base, &playlist_url, &media),
        }
    }
}

fn authorize(mut url: Url, client_id: &str, secret: Option<&str>) -> Result<Url, Failure> {
    url.set_fragment(None);
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("client_id", client_id);
        if let Some(secret) = secret {
            query.append_pair("secret_token", secret);
        }
    }
    Ok(url)
}

fn preview_location(url: &Url) -> bool {
    let path = url.path();
    path.contains("/preview/0/30/") || path.contains("/playlist/0/30/")
}

async fn fetch_playlist(media: &reqwest::Client, url: Url) -> Result<Vec<u8>, Attempt> {
    let response = media
        .get(url)
        .timeout(PLAYLIST_TIMEOUT)
        .header(
            ACCEPT,
            HeaderValue::from_static("application/vnd.apple.mpegurl,*/*"),
        )
        .send()
        .await
        .map_err(|err| Attempt::Failed(media_transport(err)))?;
    let status = response.status();
    if !status.is_success() {
        log_media_status(status);
        return Err(Attempt::from_failure(media_status(status)));
    }
    read_limited(response, PLAYLIST_LIMIT, media_transport)
        .await
        .map_err(Attempt::Failed)
}

async fn open_media(
    media: &reqwest::Client,
    url: Url,
    range: Option<&ByteRange>,
) -> Result<reqwest::Response, Failure> {
    let mut request = media
        .get(url)
        .header(ACCEPT, HeaderValue::from_static("audio/*,*/*"));
    if let Some(range) = range {
        request = request.header(RANGE, range_header(range)?);
    }
    let response = request.send().await.map_err(media_transport)?;
    let status = response.status();
    if status.is_success() {
        Ok(response)
    } else {
        log_media_status(status);
        Err(media_status(status))
    }
}

fn range_header(range: &ByteRange) -> Result<HeaderValue, Failure> {
    let Some(offset) = range.offset else {
        log::warn!("soundcloud.audio.failed reason=byte_range");
        return Err(Failure::BadResponse);
    };
    if range.length == 0 {
        return Err(Failure::BadResponse);
    }
    let end = offset
        .checked_add(range.length - 1)
        .ok_or(Failure::BadResponse)?;
    HeaderValue::try_from(format!("bytes={offset}-{end}")).map_err(|_| Failure::BadResponse)
}

fn parse_playlist(bytes: &[u8]) -> Result<Playlist, Attempt> {
    // The parser error quotes the playlist, and a playlist carries signed segment
    // addresses. Log only that it could not be read.
    m3u8_rs::parse_playlist_res(bytes).map_err(|_| {
        log::warn!("soundcloud.audio.failed reason=playlist");
        Attempt::Failed(Failure::BadResponse)
    })
}

fn best_variant(master: &MasterPlaylist) -> Option<&VariantStream> {
    master
        .variants
        .iter()
        .filter(|variant| !variant.is_i_frame)
        .max_by_key(|variant| variant.bandwidth)
}

fn media_pieces(
    api_base: &Url,
    playlist_url: &Url,
    media: &MediaPlaylist,
) -> Result<Vec<Piece>, Attempt> {
    if media.i_frames_only {
        log::warn!("soundcloud.audio.failed reason=playlist");
        return Err(Attempt::Failed(Failure::BadResponse));
    }
    if media.segments.is_empty() {
        return Err(Attempt::Missing);
    }
    if media.segments.iter().any(segment_encrypted) {
        log::warn!("soundcloud.audio.failed reason=encrypted");
        return Err(Attempt::Encrypted);
    }

    let mut pieces = Vec::new();
    let mut previous_map: Option<String> = None;
    for segment in &media.segments {
        if let Some(map) = &segment.map {
            if previous_map.as_deref() != Some(map.uri.as_str()) {
                push_piece(
                    &mut pieces,
                    api_base,
                    playlist_url,
                    &map.uri,
                    map.byte_range.as_ref(),
                )?;
                previous_map = Some(map.uri.clone());
            }
        } else {
            previous_map = None;
        }
        push_piece(
            &mut pieces,
            api_base,
            playlist_url,
            &segment.uri,
            segment.byte_range.as_ref(),
        )?;
    }
    Ok(pieces)
}

fn segment_encrypted(segment: &MediaSegment) -> bool {
    segment
        .key
        .as_ref()
        .is_some_and(|key| !matches!(key.method, KeyMethod::None))
}

fn push_piece(
    pieces: &mut Vec<Piece>,
    api_base: &Url,
    playlist_url: &Url,
    raw: &str,
    range: Option<&ByteRange>,
) -> Result<(), Attempt> {
    if pieces.len() == MAX_PIECES {
        log::warn!("soundcloud.audio.failed reason=playlist");
        return Err(Attempt::Failed(Failure::BadResponse));
    }
    pieces.push(Piece {
        url: resolve_media(api_base, playlist_url, raw)?,
        range: range.cloned(),
    });
    Ok(())
}

fn resolve_media(api_base: &Url, base: &Url, raw: &str) -> Result<Url, Attempt> {
    let mut url = base.join(raw).map_err(|_| {
        log::warn!("soundcloud.audio.failed reason=playlist");
        Attempt::Failed(Failure::BadResponse)
    })?;
    url.set_fragment(None);
    if media_destination(api_base, &url) {
        Ok(url)
    } else {
        log::warn!(
            "soundcloud.audio.failed reason=unexpected_host scheme={} host={}",
            url.scheme(),
            url.host_str().unwrap_or("-")
        );
        Err(Attempt::Failed(Failure::BadResponse))
    }
}

fn response_mime(headers: &HeaderMap, fallback: &Mime) -> Mime {
    headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(str::trim)
        .filter(|value| !value.eq_ignore_ascii_case("audio/mpegurl"))
        .and_then(|value| value.parse().ok())
        .filter(|mime: &Mime| mime.type_() == mime::AUDIO)
        .unwrap_or_else(|| fallback.clone())
}

fn audio_chunk<T>(chunk: Result<T, reqwest::Error>) -> io::Result<T> {
    chunk.map_err(|_| io::Error::other("soundcloud audio read failed"))
}

type Chunks = Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>;

struct Play {
    client: reqwest::Client,
    pending: VecDeque<Piece>,
    current: Option<Chunks>,
    done: bool,
}

fn segment_stream(
    client: reqwest::Client,
    pending: VecDeque<Piece>,
    current: Chunks,
) -> impl Stream<Item = io::Result<Bytes>> + Send {
    stream::unfold(
        Play {
            client,
            pending,
            current: Some(current),
            done: false,
        },
        next_chunk,
    )
}

async fn next_chunk(mut play: Play) -> Option<(io::Result<Bytes>, Play)> {
    if play.done {
        return None;
    }
    loop {
        if let Some(current) = play.current.as_mut() {
            match current.next().await {
                Some(Ok(bytes)) => return Some((Ok(bytes), play)),
                Some(Err(_)) => {
                    play.done = true;
                    return Some((Err(io::Error::other("soundcloud audio read failed")), play));
                }
                None => play.current = None,
            }
        }
        let piece = play.pending.pop_front()?;
        match open_media(&play.client, piece.url, piece.range.as_ref()).await {
            Ok(response) => play.current = Some(Box::pin(response.bytes_stream())),
            Err(_) => {
                play.done = true;
                return Some((Err(io::Error::other("soundcloud audio read failed")), play));
            }
        }
    }
}

#[derive(Deserialize)]
struct Location {
    url: String,
}

#[cfg(test)]
mod tests {
    use m3u8_rs::Playlist;
    use url::Url;

    use super::{best_variant, media_pieces, parse_playlist};

    fn api() -> Url {
        Url::parse("https://api-v2.soundcloud.com").expect("api origin")
    }

    #[test]
    fn media_playlist_starts_with_the_init_segment_once() {
        let playlist_url =
            Url::parse("https://playback.media-streaming.soundcloud.cloud/track/playlist.m3u8")
                .expect("playlist");
        let raw = b"#EXTM3U
#EXT-X-VERSION:7
#EXT-X-TARGETDURATION:10
#EXT-X-MAP:URI=\"init.mp4\"
#EXTINF:10,
seg0.m4s
#EXTINF:1,
seg1.m4s
#EXT-X-ENDLIST
";
        let Playlist::MediaPlaylist(media) = parse_playlist(raw).expect("playlist") else {
            panic!("media playlist");
        };
        let pieces = media_pieces(&api(), &playlist_url, &media).expect("pieces");
        let paths: Vec<_> = pieces.iter().map(|piece| piece.url.path()).collect();
        assert_eq!(
            paths,
            ["/track/init.mp4", "/track/seg0.m4s", "/track/seg1.m4s"]
        );
    }

    #[test]
    fn master_playlist_keeps_the_highest_bandwidth_variant() {
        let raw = b"#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=96000
low.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=160000
high.m3u8
#EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=999999,URI=\"iframe.m3u8\"
";
        let Playlist::MasterPlaylist(master) = parse_playlist(raw).expect("playlist") else {
            panic!("master playlist");
        };
        let best = best_variant(&master).expect("variant");
        assert_eq!(best.uri, "high.m3u8");
        assert!(!best.is_i_frame);
    }

    #[test]
    fn encrypted_media_is_unavailable() {
        let playlist_url =
            Url::parse("https://playback.media-streaming.soundcloud.cloud/track/playlist.m3u8")
                .expect("playlist");
        let raw = b"#EXTM3U
#EXT-X-VERSION:7
#EXT-X-TARGETDURATION:10
#EXT-X-KEY:METHOD=AES-128,URI=\"https://playback.media-streaming.soundcloud.cloud/key\"
#EXTINF:10,
seg0.m4s
#EXT-X-ENDLIST
";
        let Playlist::MediaPlaylist(media) = parse_playlist(raw).expect("playlist") else {
            panic!("media playlist");
        };
        let err = match media_pieces(&api(), &playlist_url, &media) {
            Ok(_) => panic!("encrypted playlist"),
            Err(err) => err,
        };
        assert!(matches!(err, super::Attempt::Encrypted));
    }
}
