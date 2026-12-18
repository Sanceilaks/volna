//! Complete, bounded Spotify Web API playlists and albums.

use http::HeaderValue;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use url::Url;
use volna_core::{Album, Metadata, ResolveError};

use super::{
    BAD_RESPONSE, Spotify,
    api::{Image, Track, search_track},
    item_id,
};

const MAX_TRACKS: usize = 10_000;

#[derive(Deserialize)]
struct Page<T> {
    items: Vec<T>,
    total: usize,
    offset: usize,
    next: Option<String>,
}

#[derive(Deserialize)]
struct AlbumResponse {
    id: String,
    name: String,
    total_tracks: usize,
    images: Vec<Image>,
    tracks: Page<Track>,
}

#[derive(Deserialize)]
struct PlaylistResponse {
    id: String,
    items: Option<Page<PlaylistItem>>,
    tracks: Option<Page<PlaylistItem>>,
}

#[derive(Deserialize)]
struct PlaylistItem {
    item: Option<Value>,
    track: Option<Value>,
    is_local: Option<bool>,
}

impl Spotify {
    pub(super) async fn resolve_album(
        &self,
        url: &Url,
        credential: Option<&HeaderValue>,
    ) -> Result<Option<Album>, ResolveError> {
        if !has_kind(url, "album") {
            return Ok(None);
        }
        let id = item_id(url, "album")?;
        let album: AlbumResponse = self.get(&format!("albums/{id}"), &[], credential).await?;
        if album.id != id || album.name.trim().is_empty() {
            return Err(BAD_RESPONSE);
        }
        if album.total_tracks != album.tracks.total {
            return Err(ResolveError::Upstream("spotify_album_incomplete"));
        }
        let rows = self
            .pages(
                album.tracks,
                &format!("albums/{id}/tracks"),
                credential,
                "spotify_album_incomplete",
            )
            .await?;
        let tracks = rows
            .into_iter()
            .filter_map(|track| track.into_catalog(&album.images).transpose())
            .map(|track| track.map(|track| search_track(track.metadata)))
            .collect::<Result<_, _>>()?;
        Ok(Some(Album {
            name: album.name,
            tracks,
        }))
    }

    pub(super) async fn resolve_playlist(
        &self,
        url: &Url,
        credential: Option<&HeaderValue>,
    ) -> Result<Option<Vec<Metadata>>, ResolveError> {
        if !has_kind(url, "playlist") {
            return Ok(None);
        }
        let id = item_id(url, "playlist")?;
        let playlist: PlaylistResponse = self
            .get(&format!("playlists/{id}"), &[], credential)
            .await?;
        if playlist.id != id {
            return Err(BAD_RESPONSE);
        }
        let rows = self
            .pages(
                playlist.items.or(playlist.tracks).ok_or(BAD_RESPONSE)?,
                &format!("playlists/{id}/items"),
                credential,
                "spotify_playlist_incomplete",
            )
            .await?;
        let mut tracks = Vec::new();
        for row in rows {
            if row.is_local == Some(true) {
                continue;
            }
            let Some(item) = row.item.or(row.track) else {
                continue;
            };
            match item.get("type").and_then(Value::as_str) {
                Some("episode") => continue,
                Some("track") => {}
                _ => return Err(BAD_RESPONSE),
            }
            let track: Track = serde_json::from_value(item).map_err(|_| BAD_RESPONSE)?;
            if let Some(track) = track.into_catalog(&[])? {
                tracks.push(track.metadata);
            }
        }
        Ok(Some(tracks))
    }

    async fn pages<T: DeserializeOwned>(
        &self,
        mut page: Page<T>,
        path: &str,
        credential: Option<&HeaderValue>,
        incomplete: &'static str,
    ) -> Result<Vec<T>, ResolveError> {
        let total = page.total;
        if total > MAX_TRACKS {
            return Err(ResolveError::Upstream(incomplete));
        }
        let mut rows = Vec::with_capacity(total);
        loop {
            if page.offset != rows.len()
                || page.total != total
                || page.items.len() > total - rows.len()
            {
                return Err(ResolveError::Upstream(incomplete));
            }
            let count = page.items.len();
            rows.extend(page.items);
            if rows.len() == total {
                if page.next.is_some() {
                    return Err(ResolveError::Upstream(incomplete));
                }
                return Ok(rows);
            }
            if count == 0 || page.next.is_none() {
                return Err(ResolveError::Upstream(incomplete));
            }
            // Never follow a server-supplied URL with credentials. Build the next
            // page on our fixed API origin using the number of entries consumed.
            page = self
                .get(
                    path,
                    &[("limit", "50".into()), ("offset", rows.len().to_string())],
                    credential,
                )
                .await?;
        }
    }
}

fn has_kind(url: &Url, kind: &str) -> bool {
    url.path_segments()
        .is_some_and(|segments| segments.into_iter().any(|part| part == kind))
}
