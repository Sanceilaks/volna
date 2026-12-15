//! The few catalog fields a track listing needs.
//!
//! The response carries many more fields. They are ignored so an addition upstream
//! does not break metadata, and so a nested substitute track is not parsed again.

use serde::Deserialize;
use url::Url;
use volna_core::Metadata;

use crate::error::Failure;

const SOURCE: &str = "yandex-music";
const ARTWORK_SIZE: &str = "400x400";

/// Reads the first track from a catalog envelope.
pub(crate) fn track_from_payload(bytes: &[u8]) -> Result<Metadata, Failure> {
    let envelope: Envelope = serde_json::from_slice(bytes).map_err(decode_failure)?;
    let tracks = envelope.result.ok_or(Failure::NotFound)?;
    let track = tracks.into_iter().next().ok_or(Failure::NotFound)?;
    track.into_metadata()
}

fn decode_failure(err: serde_json::Error) -> Failure {
    log::debug!("yandex.music.track.failed reason=decode error={err}");
    Failure::BadResponse
}

#[derive(Debug, Deserialize)]
struct Envelope {
    result: Option<Vec<Track>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Track {
    id: TrackId,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    artists: Option<Vec<Artist>>,
    #[serde(default)]
    duration_ms: Option<i64>,
    #[serde(default)]
    cover_uri: Option<String>,
    #[serde(default)]
    og_image: Option<String>,
    #[serde(default)]
    albums: Option<Vec<Album>>,
}

#[derive(Debug, Deserialize)]
struct Artist {
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Album {
    #[serde(default)]
    cover_uri: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum TrackId {
    Number(u64),
    Text(String),
}

impl Track {
    pub(super) fn into_metadata(self) -> Result<Metadata, Failure> {
        let artwork_url = first_artwork(&self);
        let artist = artist_line(self.artists.as_deref().unwrap_or(&[]));
        let duration_ms = non_negative_ms(self.duration_ms);
        Ok(Metadata {
            id: self.id.into_metadata_id()?,
            source: SOURCE,
            title: required_title(self.title)?,
            artist,
            duration_ms,
            artwork_url,
        })
    }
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

fn artist_line(artists: &[Artist]) -> Option<String> {
    let mut line = String::new();
    for name in artists.iter().filter_map(|artist| artist.name.as_deref()) {
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        if !line.is_empty() {
            line.push_str(", ");
        }
        line.push_str(name);
    }
    if line.is_empty() { None } else { Some(line) }
}

fn non_negative_ms(duration_ms: Option<i64>) -> Option<u64> {
    duration_ms
        .filter(|duration| *duration >= 0)
        .and_then(|duration| u64::try_from(duration).ok())
}

fn first_artwork(track: &Track) -> Option<String> {
    let direct = track
        .cover_uri
        .as_deref()
        .into_iter()
        .chain(track.og_image.as_deref());
    for template in direct {
        if let Some(url) = avatar_url(template) {
            return Some(url);
        }
    }
    track
        .albums
        .iter()
        .flatten()
        .find_map(|album| album.cover_uri.as_deref().and_then(avatar_url))
}

/// Turns a Yandex cover template into an `https` URL on an avatars host.
///
/// The catalog stores `%%` where a pixel size belongs. Userinfo, a non-default port,
/// and any other host are dropped so the metadata URL cannot carry credentials or
/// leave Yandex's image hosts.
fn avatar_url(template: &str) -> Option<String> {
    let template = template.trim();
    if template.is_empty() || template.bytes().any(|byte| byte.is_ascii_whitespace()) {
        return None;
    }
    if !template.starts_with("https://") && template.contains("://") {
        return None;
    }
    let sized = template.replace("%%", ARTWORK_SIZE);
    let with_scheme = if sized.starts_with("https://") {
        sized
    } else {
        format!("https://{sized}")
    };
    let mut url = Url::parse(&with_scheme).ok()?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || !is_avatar_host(url.host_str()?)
    {
        return None;
    }
    let path = url.path();
    if path.is_empty() || path == "/" {
        return None;
    }
    url.set_query(None);
    url.set_fragment(None);
    Some(url.to_string())
}

fn is_avatar_host(host: &str) -> bool {
    let mut labels = host.split('.');
    matches!(
        (
            labels.next(),
            labels.next(),
            labels.next(),
            labels.next(),
            labels.next()
        ),
        (Some("avatars"), Some("yandex"), Some("net"), None, None)
            | (
                Some("avatars"),
                Some("mds"),
                Some("yandex"),
                Some("net"),
                None
            )
    )
}

#[cfg(test)]
mod tests {
    use super::{Failure, Track, avatar_url};

    #[test]
    fn maps_the_fields_metadata_needs() {
        let track: Track = serde_json::from_str(
            r#"{
                "id": 20,
                "title": " Night Tide ",
                "artists": [{"name": "Harbor"}, {"name": " "}, {"name": "Bay"}],
                "durationMs": 185000,
                "coverUri": "https://evil.example/cover/%%",
                "ogImage": "avatars.yandex.net/get-music-content/cover/%%",
                "substituted": {"id": "21", "title": "Other"}
            }"#,
        )
        .expect("fixture track");
        let metadata = track.into_metadata().expect("metadata");
        assert_eq!(metadata.id, "20");
        assert_eq!(metadata.source, "yandex-music");
        assert_eq!(metadata.title, "Night Tide");
        assert_eq!(metadata.artist.as_deref(), Some("Harbor, Bay"));
        assert_eq!(metadata.duration_ms, Some(185_000));
        assert_eq!(
            metadata.artwork_url.as_deref(),
            Some("https://avatars.yandex.net/get-music-content/cover/400x400")
        );
    }

    #[test]
    fn rejects_a_blank_title() {
        let track: Track = serde_json::from_str(r#"{"id":"20","title":"  "}"#).expect("fixture");
        assert!(matches!(track.into_metadata(), Err(Failure::BadResponse)));
    }

    #[test]
    fn drops_a_negative_duration_and_uses_the_album_cover() {
        let track: Track = serde_json::from_str(
            r#"{
                "id": "20",
                "title": "Night Tide",
                "durationMs": -1,
                "albums": [{"coverUri": "avatars.mds.yandex.net/get-music-content/album/%%"}]
            }"#,
        )
        .expect("fixture track");
        let metadata = track.into_metadata().expect("metadata");
        assert_eq!(metadata.duration_ms, None);
        assert_eq!(metadata.artist, None);
        assert_eq!(
            metadata.artwork_url.as_deref(),
            Some("https://avatars.mds.yandex.net/get-music-content/album/400x400")
        );
    }

    #[test]
    fn builds_avatar_urls() {
        let cases = [
            (
                "avatars.yandex.net/get-music-content/cover/%%",
                Some("https://avatars.yandex.net/get-music-content/cover/400x400"),
            ),
            (
                "https://avatars.mds.yandex.net/get-music-content/cover/%%",
                Some("https://avatars.mds.yandex.net/get-music-content/cover/400x400"),
            ),
            ("https://evil.example/cover/%%", None),
            ("http://avatars.yandex.net/cover/%%", None),
            ("https://avatars.yandex.net:444/cover/%%", None),
            ("https://user:pass@avatars.yandex.net/cover/%%", None),
            (
                "https://avatars.yandex.net/%%?size=1",
                Some("https://avatars.yandex.net/400x400"),
            ),
        ];
        for (template, expected) in cases {
            assert_eq!(avatar_url(template).as_deref(), expected, "{template}");
        }
    }
}
