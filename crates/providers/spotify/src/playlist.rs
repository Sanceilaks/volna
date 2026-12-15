//! Public Spotify embed playlist catalog.

use serde::Deserialize;
use url::Url;
use volna_core::{Metadata, ResolveError};

use super::{BAD_PATH, BAD_RESPONSE, NOT_FOUND, embed, item_id, valid_id};

pub(super) fn playlist_id(url: &Url) -> Result<Option<&str>, ResolveError> {
    if !url
        .path_segments()
        .is_some_and(|segments| segments.into_iter().any(|part| part == "playlist"))
    {
        return Ok(None);
    }
    item_id(url, "playlist").map(Some).map_err(|_| BAD_PATH)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Playlist {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    track_list: Vec<Row>,
    track_count: Option<usize>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    uri: String,
    title: String,
    subtitle: Option<String>,
    duration: Option<u64>,
}

pub(super) fn metadata(html: &str, id: &str) -> Result<Vec<Metadata>, ResolveError> {
    collection_metadata(html, id, "playlist")
}

pub(super) fn collection_metadata(
    html: &str,
    id: &str,
    kind: &str,
) -> Result<Vec<Metadata>, ResolveError> {
    let entity = embed::entity(html)?;
    let playlist: Playlist = serde_json::from_value(entity).map_err(|_| BAD_RESPONSE)?;
    if playlist.id != id || playlist.kind != kind {
        return Err(NOT_FOUND);
    }
    // Never present a known truncated embed as a complete playlist.
    if playlist.track_list.len() > 10_000
        || (kind == "album" && playlist.track_count.is_none())
        || playlist
            .track_count
            .is_some_and(|count| count != playlist.track_list.len())
    {
        return Err(ResolveError::Upstream(if kind == "album" {
            "spotify_album_incomplete"
        } else {
            "spotify_playlist_incomplete"
        }));
    }
    playlist
        .track_list
        .into_iter()
        .map(|row| {
            let id = row
                .uri
                .strip_prefix("spotify:track:")
                .filter(|id| valid_id(id))
                .ok_or(BAD_RESPONSE)?;
            let title = row.title.trim();
            if title.is_empty() {
                return Err(BAD_RESPONSE);
            }
            Ok(Metadata {
                id: id.to_owned(),
                source: "spotify",
                title: title.to_owned(),
                artist: row
                    .subtitle
                    .map(|artist| artist.trim().to_owned())
                    .filter(|artist| !artist.is_empty()),
                duration_ms: row.duration.filter(|duration| *duration != 0),
                artwork_url: None,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_an_embed_error_page_as_not_found() {
        let page = r#"<script id="__NEXT_DATA__" type="application/json">
        {"props":{"pageProps":{"status":404,"title":"Page not found"}},
         "page":"/playlist/[id]","query":{"id":"5NH20mqK3oqinDhaLMNKo7"}}
        </script>"#;
        assert!(matches!(
            metadata(page, "5NH20mqK3oqinDhaLMNKo7"),
            Err(ResolveError::NotFound("spotify_not_found"))
        ));
    }

    #[test]
    fn albums_require_a_complete_public_catalog() {
        let page = r#"<script id="__NEXT_DATA__">{"props":{"pageProps":{"state":{"data":{"entity":{
            "type":"album","id":"4cOdK2wGLETKBW3PvgPWqT","trackCount":2,
            "trackList":[
                {"uri":"spotify:track:4cOdK2wGLETKBW3PvgPWqT","title":"First"},
                {"uri":"spotify:track:4cOdK2wGLETKBW3PvgPWqT","title":"First"}
            ]
        }}}}}}</script>"#;
        let id = "4cOdK2wGLETKBW3PvgPWqT";
        assert_eq!(collection_metadata(page, id, "album").unwrap().len(), 2);
        for page in [
            page.replace("\"trackCount\":2,", ""),
            page.replace("\"trackCount\":2", "\"trackCount\":3"),
        ] {
            assert_eq!(
                collection_metadata(&page, id, "album").unwrap_err().code(),
                "spotify_album_incomplete"
            );
        }
    }

    #[test]
    fn reads_playlist_embed_and_preserves_duplicate_tracks() {
        let page = r#"<script id="__NEXT_DATA__">{"props":{"pageProps":{"state":{"data":{"entity":{
            "type":"playlist","id":"37i9dQZF1DXcBWIGoYBM5M","trackCount":2,
            "trackList":[
                {"uri":"spotify:track:4cOdK2wGLETKBW3PvgPWqT","title":"Song","subtitle":"Artist","duration":123000},
                {"uri":"spotify:track:4cOdK2wGLETKBW3PvgPWqT","title":"Song","subtitle":"Artist","duration":123000}
            ]
        }}}}}}</script>"#;
        let tracks = metadata(page, "37i9dQZF1DXcBWIGoYBM5M").unwrap();
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].id, "4cOdK2wGLETKBW3PvgPWqT");
        assert_eq!(tracks[0].artist.as_deref(), Some("Artist"));
        assert_eq!(tracks[0].duration_ms, Some(123_000));
        assert!(metadata(page, "wrong-id").is_err());
        assert!(
            metadata(
                &page.replace(r#""trackCount":2"#, r#""trackCount":3"#),
                "37i9dQZF1DXcBWIGoYBM5M"
            )
            .is_err()
        );
        for prefix in ["playlist", "embed/playlist", "intl-de/playlist"] {
            let url = Url::parse(&format!(
                "https://open.spotify.com/{prefix}/37i9dQZF1DXcBWIGoYBM5M"
            ))
            .unwrap();
            assert_eq!(playlist_id(&url).unwrap(), Some("37i9dQZF1DXcBWIGoYBM5M"));
        }
    }
}
