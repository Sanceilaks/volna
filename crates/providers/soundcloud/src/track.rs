//! The catalog fields one track needs, and the playable representations beside them.
//!
//! The API payload carries many more fields. They are ignored so an addition
//! upstream does not break metadata. A profile or a playlist is not a track.

use mime::Mime;
use serde::Deserialize;
use url::Url;
use volna_core::Metadata;

use crate::error::Failure;
use crate::host::is_domain;
use crate::upstream::same_origin;

const SOURCE: &str = "soundcloud";

/// One resolved track and the representations that can play it, best first.
#[derive(Debug)]
pub(crate) struct Track {
    pub(crate) metadata: Metadata,
    pub(crate) candidates: Vec<Candidate>,
    /// The API marked the track as blocked. An empty candidate list is then
    /// unavailable rather than missing.
    pub(crate) blocked: bool,
}

/// One API address that yields a file or a playlist.
#[derive(Debug)]
pub(crate) struct Candidate {
    pub(crate) endpoint: Url,
    pub(crate) protocol: Protocol,
    pub(crate) mime: Mime,
    pub(crate) preview: bool,
    bitrate: u32,
    quality: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Protocol {
    Progressive,
    Hls,
}

impl Protocol {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Progressive => "progressive",
            Self::Hls => "hls",
        }
    }
}

/// Reads a track payload into metadata and ranked representations.
pub(crate) fn track_from_payload(bytes: &[u8], api_base: &Url) -> Result<Track, Failure> {
    let wire: Wire = serde_json::from_slice(bytes).map_err(|err| {
        log::debug!("soundcloud.track.failed reason=decode error={err}");
        Failure::BadResponse
    })?;
    let candidates = candidates(
        wire.media
            .as_ref()
            .map(|media| media.transcodings.as_slice())
            .unwrap_or_default(),
        api_base,
    );
    let blocked = wire.policy.as_deref() == Some("BLOCK");
    Ok(Track {
        metadata: wire.into_metadata()?,
        candidates,
        blocked,
    })
}

fn candidates(raw: &[Transcoding], api_base: &Url) -> Vec<Candidate> {
    let mut listed: Vec<Candidate> = raw
        .iter()
        .filter_map(|item| candidate(item, api_base))
        .collect();
    // A full track outranks a preview. A single file outranks a playlist, then a
    // higher bitrate wins. MP3 breaks a tie so an explicit MP3 download can match.
    listed.sort_by_key(|candidate| std::cmp::Reverse(rank(candidate)));
    listed
}

fn rank(candidate: &Candidate) -> (bool, bool, u32, u8, bool) {
    (
        !candidate.preview,
        candidate.protocol == Protocol::Progressive,
        candidate.bitrate,
        candidate.quality,
        candidate.mime.essence_str() == "audio/mpeg",
    )
}

fn candidate(item: &Transcoding, api_base: &Url) -> Option<Candidate> {
    let preset = item.preset.as_deref()?;
    let family = preset.split('_').next().unwrap_or(preset);
    if family.is_empty() || family == "abr" {
        log::debug!("soundcloud.audio.skipped reason=preset preset={family}");
        return None;
    }
    let protocol = protocol(
        item.format
            .as_ref()
            .and_then(|format| format.protocol.as_deref()),
        &item.url,
    )?;
    let mime = item
        .format
        .as_ref()
        .and_then(|format| format.mime_type.as_deref())
        .and_then(audio_type)?;
    let mut endpoint = Url::parse(item.url.trim()).ok()?;
    endpoint.set_fragment(None);
    if !same_origin(api_base, &endpoint) {
        log::warn!(
            "soundcloud.audio.skipped reason=unexpected_host scheme={} host={}",
            endpoint.scheme(),
            endpoint.host_str().unwrap_or("-")
        );
        return None;
    }
    Some(Candidate {
        endpoint,
        protocol,
        mime,
        preview: item.snipped || item.url.contains("/preview/"),
        bitrate: bitrate(preset),
        quality: quality(item.quality.as_deref()),
    })
}

fn protocol(raw: Option<&str>, format_url: &str) -> Option<Protocol> {
    let mut raw = raw.unwrap_or("http");
    if raw.starts_with("ctr-")
        || raw.starts_with("cbc-")
        || raw == "encrypted-hls"
        || format_url.contains("/encrypted-hls")
    {
        log::debug!("soundcloud.audio.skipped reason=encrypted");
        return None;
    }
    if raw == "progressive" {
        raw = "http";
    }
    if raw != "hls" && format_url.contains("/hls") {
        raw = "hls";
    }
    match raw {
        "http" => Some(Protocol::Progressive),
        "hls" => Some(Protocol::Hls),
        _ => None,
    }
}

fn audio_type(raw: &str) -> Option<Mime> {
    let essence = raw.split(';').next()?.trim();
    if essence.eq_ignore_ascii_case("audio/mpegurl") {
        return None;
    }
    let mime: Mime = essence.parse().ok()?;
    (mime.type_() == mime::AUDIO).then_some(mime)
}

fn bitrate(preset: &str) -> u32 {
    let Some(number) = preset.strip_suffix('k') else {
        return 0;
    };
    number
        .rsplit(|ch: char| !ch.is_ascii_digit())
        .next()
        .unwrap_or("")
        .parse()
        .unwrap_or(0)
}

fn quality(raw: Option<&str>) -> u8 {
    match raw {
        Some("hq") => 2,
        Some("sq") => 1,
        _ => 0,
    }
}

fn required_title(title: Option<String>) -> Result<String, Failure> {
    let Some(title) = title else {
        return Err(Failure::BadResponse);
    };
    match title.trim() {
        "" => Err(Failure::BadResponse),
        trimmed if trimmed.len() == title.len() => Ok(title),
        trimmed => Ok(trimmed.to_owned()),
    }
}

fn nonempty(value: Option<String>) -> Option<String> {
    let value = value?;
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else if trimmed.len() == value.len() {
        Some(value)
    } else {
        Some(trimmed.to_owned())
    }
}

fn duration_ms(value: Option<f64>) -> Option<u64> {
    let value = value?;
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    let rounded = value.round();
    if rounded > u64::MAX as f64 {
        None
    } else {
        Some(rounded as u64)
    }
}

/// A square JPEG on `sndcdn.com`. Sized names such as `large` become `t500x500`.
fn artwork_url(raw: Option<String>) -> Option<String> {
    let raw = raw?;
    let mut url = Url::parse(raw.trim()).ok()?;
    let host = url.host_str()?;
    if url.scheme() != "https" || !is_domain(host, "sndcdn.com") {
        return None;
    }
    if let Some(path) = upgraded_artwork_path(url.path()) {
        url.set_path(&path);
    }
    url.set_query(None);
    url.set_fragment(None);
    Some(url.into())
}

fn upgraded_artwork_path(path: &str) -> Option<String> {
    let (dir, file) = path.rsplit_once('/')?;
    let (stem, ext) = file.rsplit_once('.')?;
    if !matches!(ext, "jpg" | "jpeg" | "png") {
        return None;
    }
    let (prefix, size) = stem.rsplit_once('-')?;
    if size.is_empty() || !size.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return None;
    }
    Some(format!("{dir}/{prefix}-t500x500.jpg"))
}

#[derive(Deserialize)]
pub(crate) struct Wire {
    kind: String,
    id: TrackId,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    duration: Option<f64>,
    #[serde(default)]
    artwork_url: Option<String>,
    #[serde(default)]
    user: Option<User>,
    #[serde(default)]
    publisher_metadata: Option<Publisher>,
    #[serde(default)]
    media: Option<Media>,
    #[serde(default)]
    policy: Option<String>,
}

impl Wire {
    pub(crate) fn into_metadata(self) -> Result<Metadata, Failure> {
        if self.kind != "track" {
            return Err(Failure::UnsupportedPath);
        }
        let artist = nonempty(
            self.publisher_metadata
                .and_then(|publisher| publisher.artist),
        )
        .or_else(|| nonempty(self.user.as_ref().and_then(|user| user.username.clone())));
        let artwork = artwork_url(self.artwork_url)
            .or_else(|| artwork_url(self.user.and_then(|user| user.avatar_url)));
        Ok(Metadata {
            id: self.id.into_metadata_id()?,
            source: SOURCE,
            title: required_title(self.title)?,
            artist,
            duration_ms: duration_ms(self.duration),
            artwork_url: artwork,
        })
    }
}

#[derive(Deserialize)]
struct User {
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    avatar_url: Option<String>,
}

#[derive(Deserialize)]
struct Publisher {
    #[serde(default)]
    artist: Option<String>,
}

#[derive(Default, Deserialize)]
struct Media {
    #[serde(default)]
    transcodings: Vec<Transcoding>,
}

#[derive(Deserialize)]
struct Transcoding {
    url: String,
    #[serde(default)]
    preset: Option<String>,
    #[serde(default)]
    snipped: bool,
    #[serde(default)]
    quality: Option<String>,
    #[serde(default)]
    format: Option<Format>,
}

#[derive(Deserialize)]
struct Format {
    #[serde(default)]
    protocol: Option<String>,
    #[serde(default)]
    mime_type: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum TrackId {
    Number(u64),
    Text(String),
}

impl TrackId {
    fn into_metadata_id(self) -> Result<String, Failure> {
        match self {
            Self::Number(id) => Ok(id.to_string()),
            Self::Text(id) if !id.is_empty() => Ok(id),
            Self::Text(_) => Err(Failure::BadResponse),
        }
    }
}

#[cfg(test)]
mod tests {
    use url::Url;

    use super::{Protocol, track_from_payload};
    use crate::error::Failure;

    fn base() -> Url {
        Url::parse("https://api-v2.soundcloud.com").expect("api origin")
    }

    #[test]
    fn reads_metadata_and_prefers_a_full_file() {
        let body = r#"{
            "kind": "track",
            "id": 20,
            "title": " Night Tide ",
            "duration": 185000,
            "artwork_url": "https://i1.sndcdn.com/artworks-000067273316-smsiqx-large.jpg",
            "policy": "ALLOW",
            "user": {"username": "Uploader", "avatar_url": "https://i1.sndcdn.com/avatars-a-original.jpg"},
            "publisher_metadata": {"artist": "Harbor"},
            "media": {"transcodings": [
                {"url": "https://evil.example/stream", "preset": "mp3_320k", "snipped": false,
                 "format": {"protocol": "progressive", "mime_type": "audio/mpeg"}},
                {"url": "https://api-v2.soundcloud.com/media/preview", "preset": "mp3_320k", "snipped": true,
                 "format": {"protocol": "progressive", "mime_type": "audio/mpeg"}},
                {"url": "https://api-v2.soundcloud.com/media/abr", "preset": "abr_sq", "snipped": false,
                 "format": {"protocol": "hls", "mime_type": "audio/mpegurl"}},
                {"url": "https://api-v2.soundcloud.com/media/encrypted", "preset": "aac_256k", "snipped": false,
                 "format": {"protocol": "encrypted-hls", "mime_type": "audio/mp4"}},
                {"url": "https://api-v2.soundcloud.com/media/hls", "preset": "aac_160k", "snipped": false, "quality": "sq",
                 "format": {"protocol": "hls", "mime_type": "audio/mp4; codecs=\"mp4a.40.2\""}},
                {"url": "https://api-v2.soundcloud.com/media/file", "preset": "mp3_128k", "snipped": false, "quality": "sq",
                 "format": {"protocol": "progressive", "mime_type": "audio/mpeg"}}
            ]}
        }"#;
        let track = track_from_payload(body.as_bytes(), &base()).expect("track");
        assert_eq!(track.metadata.id, "20");
        assert_eq!(track.metadata.source, "soundcloud");
        assert_eq!(track.metadata.title, "Night Tide");
        assert_eq!(track.metadata.artist.as_deref(), Some("Harbor"));
        assert_eq!(track.metadata.duration_ms, Some(185_000));
        assert_eq!(
            track.metadata.artwork_url.as_deref(),
            Some("https://i1.sndcdn.com/artworks-000067273316-smsiqx-t500x500.jpg")
        );
        assert!(!track.blocked);
        let protocols: Vec<_> = track
            .candidates
            .iter()
            .map(|candidate| {
                (
                    candidate.protocol,
                    candidate.preview,
                    candidate.endpoint.path(),
                )
            })
            .collect();
        assert_eq!(
            protocols,
            [
                (Protocol::Progressive, false, "/media/file"),
                (Protocol::Hls, false, "/media/hls"),
                (Protocol::Progressive, true, "/media/preview"),
            ]
        );
    }

    #[test]
    fn artist_falls_back_to_the_uploader_and_avatar() {
        let body = r#"{
            "kind": "track",
            "id": "20",
            "title": "Night Tide",
            "user": {"username": " Harbor ", "avatar_url": "https://i1.sndcdn.com/avatars-a-original.png"}
        }"#;
        let track = track_from_payload(body.as_bytes(), &base()).expect("track");
        assert_eq!(track.metadata.artist.as_deref(), Some("Harbor"));
        assert_eq!(
            track.metadata.artwork_url.as_deref(),
            Some("https://i1.sndcdn.com/avatars-a-t500x500.jpg")
        );
        assert!(track.metadata.duration_ms.is_none());
    }

    #[test]
    fn a_playlist_is_not_a_track() {
        let body = r#"{"kind":"playlist","id":1,"title":"EP"}"#;
        let err = track_from_payload(body.as_bytes(), &base()).expect_err("playlist");
        assert!(matches!(err, Failure::UnsupportedPath));
    }

    #[test]
    fn drops_artwork_that_is_not_on_the_image_host() {
        let body = r#"{
            "kind": "track",
            "id": 1,
            "title": "Night Tide",
            "artwork_url": "http://i1.sndcdn.com/artworks-a-large.jpg"
        }"#;
        let track = track_from_payload(body.as_bytes(), &base()).expect("track");
        assert_eq!(track.metadata.artwork_url, None);
    }
}
