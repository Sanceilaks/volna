use std::sync::LazyLock;

use regex::Regex;
use serde::Deserialize;
use url::Url;
use volna_core::{Metadata, ResolveError};

use super::{BAD_RESPONSE, NOT_FOUND};

pub(super) struct CatalogTrack {
    pub(super) metadata: Metadata,
    pub(super) primary_artist: Option<String>,
}

#[derive(Deserialize)]
struct Track {
    #[serde(rename = "type")]
    kind: String,
    id: String,
    name: String,
    #[serde(default)]
    artists: Vec<Artist>,
    duration: Option<u64>,
    #[serde(rename = "visualIdentity")]
    visual_identity: Option<VisualIdentity>,
}

#[derive(Deserialize)]
struct Artist {
    name: String,
}

#[derive(Deserialize)]
struct VisualIdentity {
    #[serde(default)]
    image: Vec<Image>,
}

#[derive(Deserialize)]
struct Image {
    url: String,
    #[serde(rename = "maxWidth")]
    width: Option<u32>,
}

pub(super) fn metadata(html: &str, id: &str) -> Result<CatalogTrack, ResolveError> {
    let entity = entity(html)?;
    let track = Track::deserialize(entity).map_err(|_| BAD_RESPONSE)?;
    if track.kind != "track" || track.id != id {
        return Err(NOT_FOUND);
    }
    catalog_track(track)
}

pub(super) fn entity(html: &str) -> Result<serde_json::Value, ResolveError> {
    static DATA: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?s)<script\b[^>]*\bid=["']__NEXT_DATA__["'][^>]*>(.*?)</script\s*>"#)
            .expect("Spotify embed data pattern")
    });
    let payload = DATA
        .captures(html)
        .and_then(|capture| capture.get(1))
        .ok_or(BAD_RESPONSE)?;
    let mut page: serde_json::Value =
        serde_json::from_str(payload.as_str()).map_err(|_| BAD_RESPONSE)?;
    if matches!(
        page.pointer("/props/pageProps/status")
            .and_then(serde_json::Value::as_u64),
        Some(404 | 410)
    ) {
        return Err(NOT_FOUND);
    }
    page.pointer_mut("/props/pageProps/state/data/entity")
        .map(serde_json::Value::take)
        .filter(|entity| !entity.is_null())
        .ok_or(BAD_RESPONSE)
}

fn catalog_track(track: Track) -> Result<CatalogTrack, ResolveError> {
    let title = track.name.trim();
    if title.is_empty() {
        return Err(BAD_RESPONSE);
    }

    let artists: Vec<_> = track
        .artists
        .iter()
        .map(|artist| artist.name.trim())
        .filter(|artist| !artist.is_empty())
        .collect();
    let artwork_url = track.visual_identity.and_then(|identity| {
        identity
            .image
            .into_iter()
            .filter(|image| valid_artwork(&image.url))
            .max_by_key(|image| image.width)
            .map(|image| image.url)
    });
    Ok(CatalogTrack {
        primary_artist: artists.first().map(|artist| (*artist).to_owned()),
        metadata: Metadata {
            id: track.id,
            source: "spotify",
            title: title.to_owned(),
            artist: (!artists.is_empty()).then(|| artists.join(", ")),
            duration_ms: track.duration.filter(|duration| *duration != 0),
            artwork_url,
        },
    })
}

pub(super) fn valid_artwork(raw: &str) -> bool {
    Url::parse(raw).is_ok_and(|url| {
        url.scheme() == "https"
            && url.username().is_empty()
            && url.password().is_none()
            && url.port().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && url
                .host_str()
                .is_some_and(|host| host == "i.scdn.co" || host.ends_with(".spotifycdn.com"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_catalog_metadata_from_the_matching_embed() {
        let page = r#"<script id="__NEXT_DATA__" type="application/json">
        {"props":{"pageProps":{"state":{"data":{"entity":{
            "id":"4cOdK2wGLETKBW3PvgPWqT","type":"track","name":"Example Song","duration":213560,
            "artists":[{"name":"An Artist"},{"name":"A Guest"}],
            "visualIdentity":{"image":[
                {"url":"https://i.scdn.co/image/example","maxWidth":640},
                {"url":"https://wrong.invalid/image","maxWidth":800}
            ]},
            "audioPreview":{"url":"https://example.invalid/preview"}
        }}}}}}
        </script>"#;
        let track = metadata(page, "4cOdK2wGLETKBW3PvgPWqT").expect("track metadata");
        assert_eq!(track.primary_artist.as_deref(), Some("An Artist"));
        let metadata = track.metadata;
        assert_eq!(metadata.source, "spotify");
        assert_eq!(metadata.artist.as_deref(), Some("An Artist, A Guest"));
        assert_eq!(
            metadata.artwork_url.as_deref(),
            Some("https://i.scdn.co/image/example")
        );
        assert_eq!(metadata.duration_ms, Some(213560));
        assert!(super::metadata(page, "different").is_err());
    }
}
