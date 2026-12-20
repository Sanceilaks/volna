//! Public profile feeds as ordered metadata collections.

use std::collections::{HashMap, HashSet};

use futures_util::{StreamExt, TryStreamExt, stream};
use serde::Deserialize;
use serde_json::Value;
use url::Url;
use volna_core::Metadata;

use super::{
    SoundCloud,
    error::Failure,
    link::{Host, classify_host},
    track::Wire,
    upstream::{fetch_api, resolve_url, same_origin},
};

const PAGE_LIMIT: usize = 50;
const MAX_PAGES: usize = 200;
const MAX_TRACKS: usize = 10_000;
const HYDRATION_CONCURRENCY: usize = 8;

#[derive(Clone, Copy)]
enum Feed {
    Likes,
    Tracks,
    Albums,
    Reposts,
    Spotlight,
}

impl Feed {
    fn name(self) -> &'static str {
        match self {
            Self::Likes => "likes",
            Self::Tracks => "tracks",
            Self::Albums => "albums",
            Self::Reposts => "reposts",
            Self::Spotlight => "spotlight",
        }
    }

    fn path(self, user_id: u64) -> String {
        match self {
            Self::Likes => format!("/users/{user_id}/likes"),
            Self::Tracks => format!("/users/{user_id}/tracks"),
            Self::Albums => format!("/users/{user_id}/albums"),
            Self::Reposts => format!("/stream/users/{user_id}/reposts"),
            Self::Spotlight => format!("/users/{user_id}/spotlight"),
        }
    }

    fn expands_albums(self) -> bool {
        matches!(self, Self::Albums)
    }
}

impl SoundCloud {
    pub(super) async fn resolve_profile(
        &self,
        url: &Url,
    ) -> Result<Option<Vec<Metadata>>, Failure> {
        let Some((profile, feed)) = profile_feed(url)? else {
            return Ok(None);
        };
        log::debug!("soundcloud.profile.started feed={}", feed.name());
        let user_id = self.profile_user_id(&profile).await?;
        let mut endpoint = self.feed_endpoint(feed, user_id)?;
        let mut tracks = Vec::new();
        let mut seen_pages = HashSet::new();
        for _ in 0..MAX_PAGES {
            if !seen_pages.insert(page_key(&endpoint)) {
                return Err(Failure::BadResponse);
            }
            let bytes = fetch_api(
                &self.api,
                &self.api_base,
                &self.web,
                &self.web_base,
                &self.cached_id,
                |id| with_client_id(&endpoint, id),
            )
            .await?;
            let page: FeedPage =
                serde_json::from_slice(&bytes).map_err(|_| Failure::BadResponse)?;
            self.append_feed(&mut tracks, feed, page.collection).await?;
            let Some(next) = page.next_href.filter(|href| !href.is_empty()) else {
                log::info!(
                    "soundcloud.profile.resolved feed={} tracks={}",
                    feed.name(),
                    tracks.len()
                );
                return Ok(Some(tracks));
            };
            endpoint = self.next_feed_page(&next)?;
        }
        Err(Failure::BadResponse)
    }

    async fn profile_user_id(&self, profile: &Url) -> Result<u64, Failure> {
        let bytes = fetch_api(
            &self.api,
            &self.api_base,
            &self.web,
            &self.web_base,
            &self.cached_id,
            |id| resolve_url(&self.api_base, profile.as_str(), id),
        )
        .await?;
        let user: User = serde_json::from_slice(&bytes).map_err(|_| Failure::BadResponse)?;
        if user.kind != "user" {
            return Err(Failure::UnsupportedPath);
        }
        Ok(user.id)
    }

    fn feed_endpoint(&self, feed: Feed, user_id: u64) -> Result<Url, Failure> {
        let mut endpoint = self.api_base.clone();
        endpoint.set_path(&feed.path(user_id));
        endpoint.set_query(None);
        endpoint
            .query_pairs_mut()
            .append_pair("limit", &PAGE_LIMIT.to_string())
            .append_pair("linked_partitioning", "1");
        Ok(endpoint)
    }

    fn next_feed_page(&self, href: &str) -> Result<Url, Failure> {
        let next = self.api_base.join(href).map_err(|_| Failure::BadResponse)?;
        if !same_origin(&self.api_base, &next) {
            return Err(Failure::Unavailable);
        }
        Ok(next)
    }

    async fn append_feed(
        &self,
        tracks: &mut Vec<Metadata>,
        feed: Feed,
        collection: Vec<Value>,
    ) -> Result<(), Failure> {
        if feed.expands_albums() {
            for item in collection {
                let Some(album) = album_item(item)? else {
                    continue;
                };
                let expanded = self.album_tracks(album).await?;
                if tracks.len().saturating_add(expanded.len()) > MAX_TRACKS {
                    return Err(Failure::BadResponse);
                }
                tracks.extend(expanded);
            }
            return Ok(());
        }
        let mut entries = Vec::new();
        let mut missing = Vec::new();
        let mut seen = HashSet::new();
        for item in collection {
            let Some(track) = feed_track(item)? else {
                continue;
            };
            if unplayable(&track) {
                continue;
            }
            if track.get("title").is_none() {
                let id = track
                    .get("id")
                    .and_then(Value::as_u64)
                    .ok_or(Failure::BadResponse)?;
                entries.push(Entry::Stub(id));
                if seen.insert(id) {
                    missing.push(id);
                }
            } else {
                let wire: Wire = serde_json::from_value(track).map_err(|_| Failure::BadResponse)?;
                entries.push(Entry::Ready(wire.into_metadata()?));
            }
        }
        if tracks.len().saturating_add(entries.len()) > MAX_TRACKS {
            return Err(Failure::BadResponse);
        }
        let hydrated = self.hydrate_missing(missing, None).await?;
        append_entries(tracks, entries, &hydrated)
    }

    async fn album_tracks(&self, album: Value) -> Result<Vec<Metadata>, Failure> {
        let playlist = match playlist_payload(&album) {
            Some(playlist) if complete_playlist(playlist) => playlist.clone(),
            _ => {
                let id = album
                    .get("id")
                    .and_then(Value::as_u64)
                    .ok_or(Failure::BadResponse)?;
                match self.fetch_playlist(id).await {
                    Ok(playlist) => playlist,
                    Err(Failure::NotFound) => return Ok(Vec::new()),
                    Err(err) => return Err(err),
                }
            }
        };
        self.tracks_from_playlist(playlist).await
    }

    async fn fetch_playlist(&self, id: u64) -> Result<Value, Failure> {
        let bytes = fetch_api(
            &self.api,
            &self.api_base,
            &self.web,
            &self.web_base,
            &self.cached_id,
            |client_id| {
                let mut endpoint = self.api_base.clone();
                endpoint.set_path(&format!("/playlists/{id}"));
                endpoint.set_query(None);
                endpoint
                    .query_pairs_mut()
                    .append_pair("client_id", client_id);
                Ok(endpoint)
            },
        )
        .await?;
        serde_json::from_slice(&bytes).map_err(|_| Failure::BadResponse)
    }

    async fn tracks_from_playlist(&self, playlist: Value) -> Result<Vec<Metadata>, Failure> {
        if playlist.get("kind").and_then(Value::as_str) != Some("playlist") {
            return Err(Failure::BadResponse);
        }
        let tracks = playlist
            .get("tracks")
            .and_then(Value::as_array)
            .ok_or(Failure::BadResponse)?;
        let track_count = playlist
            .get("track_count")
            .and_then(Value::as_u64)
            .ok_or(Failure::BadResponse)? as usize;
        if track_count != tracks.len() || tracks.len() > MAX_TRACKS {
            return Err(Failure::BadResponse);
        }
        let mut entries = Vec::with_capacity(tracks.len());
        let mut missing = Vec::new();
        let mut seen = HashSet::new();
        for track in tracks {
            if unplayable(track) {
                continue;
            }
            if track.get("title").is_none() {
                let id = track
                    .get("id")
                    .and_then(Value::as_u64)
                    .ok_or(Failure::BadResponse)?;
                entries.push(Entry::Stub(id));
                if seen.insert(id) {
                    missing.push(id);
                }
            } else {
                let wire: Wire =
                    serde_json::from_value(track.clone()).map_err(|_| Failure::BadResponse)?;
                entries.push(Entry::Ready(wire.into_metadata()?));
            }
        }
        let hydrated = self.hydrate_missing(missing, None).await?;
        let mut out = Vec::new();
        append_entries(&mut out, entries, &hydrated)?;
        Ok(out)
    }

    async fn hydrate_missing(
        &self,
        missing: Vec<u64>,
        secret: Option<&str>,
    ) -> Result<HashMap<u64, Metadata>, Failure> {
        stream::iter(missing)
            .map(|id| async move {
                self.hydrate_track(id, secret)
                    .await
                    .map(|metadata| (id, metadata))
            })
            .buffer_unordered(HYDRATION_CONCURRENCY)
            .try_collect()
            .await
    }
}

enum Entry {
    Ready(Metadata),
    Stub(u64),
}

#[derive(Deserialize)]
struct User {
    kind: String,
    id: u64,
}

#[derive(Deserialize)]
struct FeedPage {
    collection: Vec<Value>,
    next_href: Option<String>,
}

fn profile_feed(url: &Url) -> Result<Option<(Url, Feed)>, Failure> {
    if !matches!(url.host_str().and_then(classify_host), Some(Host::Web)) {
        return Ok(None);
    }
    let parts: Vec<&str> = url
        .path()
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    match parts.as_slice() {
        [user, name] if is_profile(user) => {
            let Some(feed) = parse_feed(name) else {
                return Ok(None);
            };
            let mut profile = url.clone();
            profile.set_path(&format!("/{user}"));
            profile.set_query(None);
            profile.set_fragment(None);
            Ok(Some((profile, feed)))
        }
        [_, name, ..] if parse_feed(name).is_some() => Err(Failure::UnsupportedPath),
        _ => Ok(None),
    }
}

fn parse_feed(name: &str) -> Option<Feed> {
    match name {
        "likes" => Some(Feed::Likes),
        "tracks" => Some(Feed::Tracks),
        "albums" => Some(Feed::Albums),
        "reposts" => Some(Feed::Reposts),
        "spotlight" => Some(Feed::Spotlight),
        _ => None,
    }
}

fn is_profile(segment: &str) -> bool {
    !segment.is_empty() && segment != "." && segment != ".."
}

fn feed_track(item: Value) -> Result<Option<Value>, Failure> {
    if item.get("playlist").is_some()
        || item.get("kind").and_then(Value::as_str) == Some("playlist")
    {
        return Ok(None);
    }
    if let Some(track) = item.get("track") {
        return Ok(Some(track.clone()));
    }
    if item.get("kind").and_then(Value::as_str) == Some("track") {
        return Ok(Some(item));
    }
    if matches!(
        item.get("kind").and_then(Value::as_str),
        Some("like" | "repost" | "track-repost" | "playlist-repost")
    ) || matches!(
        item.get("type").and_then(Value::as_str),
        Some("track-repost" | "playlist-repost" | "playlist")
    ) {
        return Ok(None);
    }
    Err(Failure::BadResponse)
}

fn album_item(item: Value) -> Result<Option<Value>, Failure> {
    if let Some(playlist) = item.get("playlist") {
        return Ok(Some(playlist.clone()));
    }
    if item.get("kind").and_then(Value::as_str) == Some("playlist") {
        return Ok(Some(item));
    }
    if item.get("track").is_some() || item.get("kind").and_then(Value::as_str) == Some("track") {
        return Ok(None);
    }
    Err(Failure::BadResponse)
}

fn playlist_payload(album: &Value) -> Option<&Value> {
    if album.get("kind").and_then(Value::as_str) == Some("playlist") {
        Some(album)
    } else {
        None
    }
}

fn complete_playlist(playlist: &Value) -> bool {
    let Some(tracks) = playlist.get("tracks").and_then(Value::as_array) else {
        return false;
    };
    playlist
        .get("track_count")
        .and_then(Value::as_u64)
        .is_some_and(|count| count as usize == tracks.len())
}

fn unplayable(track: &Value) -> bool {
    track.get("policy").and_then(Value::as_str) == Some("BLOCK")
        || track.get("streamable").and_then(Value::as_bool) == Some(false)
}

fn append_entries(
    tracks: &mut Vec<Metadata>,
    entries: Vec<Entry>,
    hydrated: &HashMap<u64, Metadata>,
) -> Result<(), Failure> {
    for entry in entries {
        tracks.push(match entry {
            Entry::Ready(metadata) => metadata,
            // Repeated entries need independently owned metadata in the output.
            Entry::Stub(id) => {
                let metadata = hydrated.get(&id).ok_or(Failure::BadResponse)?;
                Metadata {
                    id: metadata.id.clone(),
                    source: metadata.source,
                    title: metadata.title.clone(),
                    artist: metadata.artist.clone(),
                    duration_ms: metadata.duration_ms,
                    artwork_url: metadata.artwork_url.clone(),
                }
            }
        });
    }
    Ok(())
}

fn with_client_id(endpoint: &Url, client_id: &str) -> Result<Url, Failure> {
    let mut url = endpoint.clone();
    let pairs: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(key, _)| key != "client_id")
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    url.set_query(None);
    {
        let mut query = url.query_pairs_mut();
        for (key, value) in pairs {
            query.append_pair(&key, &value);
        }
        query.append_pair("client_id", client_id);
    }
    Ok(url)
}

fn page_key(url: &Url) -> String {
    let mut key = url.clone();
    let pairs: Vec<(String, String)> = key
        .query_pairs()
        .filter(|(name, _)| name != "client_id")
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect();
    key.set_query(None);
    {
        let mut query = key.query_pairs_mut();
        for (name, value) in pairs {
            query.append_pair(&name, &value);
        }
    }
    key.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::{Reply, serve};
    use volna_core::Provider;

    #[test]
    fn matches_only_public_profile_feed_links() {
        for input in [
            "https://soundcloud.com/artist/likes",
            "https://www.soundcloud.com/artist/likes/",
            "https://m.soundcloud.com/artist/likes?si=copy",
            "https://soundcloud.com/artist/tracks",
            "https://soundcloud.com/artist/albums",
            "https://soundcloud.com/artist/reposts",
            "https://soundcloud.com/artist/spotlight",
        ] {
            assert!(
                profile_feed(&Url::parse(input).unwrap()).unwrap().is_some(),
                "{input}"
            );
        }
        for input in [
            "https://soundcloud.com/artist/track",
            "https://soundcloud.com/artist",
            "https://soundcloud.com/artist/sets/ep",
            "https://api.soundcloud.com/users/1/likes",
            "https://soundcloud.com.evil.example/artist/likes",
        ] {
            assert!(
                profile_feed(&Url::parse(input).unwrap()).unwrap().is_none(),
                "{input}"
            );
        }
        assert!(
            profile_feed(&Url::parse("https://soundcloud.com/likes").unwrap())
                .unwrap()
                .is_none()
        );
        for input in [
            "https://soundcloud.com/artist/likes/tracks",
            "https://soundcloud.com/artist/likes/extra",
            "https://soundcloud.com/artist/tracks/popular",
            "https://soundcloud.com/artist/albums/extra",
        ] {
            assert!(
                profile_feed(&Url::parse(input).unwrap()).is_err(),
                "{input}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn loads_liked_tracks_across_pages_and_skips_sets() {
        let (origin, hits) = serve(|origin, path, query| match path {
            "/resolve" => {
                assert!(query.contains("soundcloud.com%2Fartist"));
                Reply::body(200, "application/json", r#"{"kind":"user","id":7}"#)
            }
            "/users/7/likes" if !query.contains("offset=2") => Reply::body(
                200,
                "application/json",
                format!(
                    r#"{{"collection":[{{"kind":"like","track":{{"kind":"track","id":2,"title":"Second"}}}},{{"kind":"like","playlist":{{"kind":"playlist","id":9,"title":"Set"}}}}],"next_href":"{}/users/7/likes?offset=2"}}"#,
                    origin.as_str().trim_end_matches('/')
                ),
            ),
            "/users/7/likes" => Reply::body(
                200,
                "application/json",
                r#"{"collection":[{"kind":"like","track":{"kind":"track","id":1,"title":"First"}},{"kind":"like","track":{"kind":"track","id":2,"title":"Second"}}]}"#,
            ),
            other => panic!("unexpected path {other}"),
        })
        .await;
        let provider = SoundCloud::with_origins(origin.clone(), origin);
        *provider.cached_id.lock().unwrap() = Some("0123456789abcdef0123456789abcdef".into());
        let tracks = provider
            .resolve_profile(&Url::parse("https://soundcloud.com/artist/likes").unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            tracks
                .iter()
                .map(|track| track.id.as_str())
                .collect::<Vec<_>>(),
            ["2", "1", "2"]
        );
        let paths: Vec<_> = hits
            .lock()
            .unwrap()
            .iter()
            .map(|hit| hit.path.clone())
            .collect();
        assert_eq!(paths, ["/resolve", "/users/7/likes", "/users/7/likes"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn loads_uploads_across_pages_and_skips_unplayable() {
        let (origin, hits) = serve(|origin, path, query| match path {
            "/resolve" => Reply::body(200, "application/json", r#"{"kind":"user","id":7}"#),
            "/users/7/tracks" if !query.contains("offset=2") => Reply::body(
                200,
                "application/json",
                format!(
                    r#"{{"collection":[{{"kind":"track","id":2,"title":"Second"}},{{"kind":"track","id":9,"title":"Blocked","policy":"BLOCK"}}],"next_href":"{}/users/7/tracks?offset=2"}}"#,
                    origin.as_str().trim_end_matches('/')
                ),
            ),
            "/users/7/tracks" => Reply::body(
                200,
                "application/json",
                r#"{"collection":[{"kind":"track","id":1,"title":"First"},{"kind":"track","id":2,"title":"Second"}]}"#,
            ),
            other => panic!("unexpected path {other}"),
        })
        .await;
        let provider = SoundCloud::with_origins(origin.clone(), origin);
        *provider.cached_id.lock().unwrap() = Some("0123456789abcdef0123456789abcdef".into());
        let tracks = provider
            .resolve_profile(&Url::parse("https://soundcloud.com/artist/tracks").unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            tracks
                .iter()
                .map(|track| track.id.as_str())
                .collect::<Vec<_>>(),
            ["2", "1", "2"]
        );
        let paths: Vec<_> = hits
            .lock()
            .unwrap()
            .iter()
            .map(|hit| hit.path.clone())
            .collect();
        assert_eq!(paths, ["/resolve", "/users/7/tracks", "/users/7/tracks"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn expands_profile_albums_into_ordered_tracks() {
        let (origin, hits) = serve(|_, path, _| match path {
            "/resolve" => Reply::body(200, "application/json", r#"{"kind":"user","id":7}"#),
            "/users/7/albums" => Reply::body(
                200,
                "application/json",
                r#"{"collection":[{"kind":"playlist","id":3,"title":"EP","track_count":2,"tracks":[{"kind":"track","id":2,"title":"Second"},{"id":1}]},{"kind":"playlist","id":4,"title":"LP"}]}"#,
            ),
            "/playlists/4" => Reply::body(
                200,
                "application/json",
                r#"{"kind":"playlist","id":4,"title":"LP","track_count":1,"tracks":[{"kind":"track","id":5,"title":"Fifth"}]}"#,
            ),
            "/tracks/1" => Reply::body(
                200,
                "application/json",
                r#"{"kind":"track","id":1,"title":"First"}"#,
            ),
            other => panic!("unexpected path {other}"),
        })
        .await;
        let provider = SoundCloud::with_origins(origin.clone(), origin);
        *provider.cached_id.lock().unwrap() = Some("0123456789abcdef0123456789abcdef".into());
        let tracks = provider
            .resolve_profile(&Url::parse("https://soundcloud.com/artist/albums").unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            tracks
                .iter()
                .map(|track| track.id.as_str())
                .collect::<Vec<_>>(),
            ["2", "1", "5"]
        );
        let paths: Vec<_> = hits
            .lock()
            .unwrap()
            .iter()
            .map(|hit| hit.path.clone())
            .collect();
        assert_eq!(
            paths,
            ["/resolve", "/users/7/albums", "/tracks/1", "/playlists/4"]
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn loads_reposts_and_spotlight_and_skips_nested_sets() {
        let (origin, _) = serve(|_, path, _| match path {
            "/resolve" => Reply::body(200, "application/json", r#"{"kind":"user","id":7}"#),
            "/stream/users/7/reposts" => Reply::body(
                200,
                "application/json",
                r#"{"collection":[{"type":"track-repost","track":{"kind":"track","id":2,"title":"Second"}},{"type":"playlist-repost","playlist":{"kind":"playlist","id":9,"title":"Set"}}]}"#,
            ),
            "/users/7/spotlight" => Reply::body(
                200,
                "application/json",
                r#"{"collection":[{"kind":"track","id":1,"title":"First"},{"kind":"playlist","id":8,"title":"Set"}]}"#,
            ),
            other => panic!("unexpected path {other}"),
        })
        .await;
        let provider = SoundCloud::with_origins(origin.clone(), origin);
        *provider.cached_id.lock().unwrap() = Some("0123456789abcdef0123456789abcdef".into());
        let reposts = provider
            .resolve_profile(&Url::parse("https://soundcloud.com/artist/reposts").unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reposts[0].id, "2");
        assert_eq!(reposts.len(), 1);
        let spotlight = provider
            .resolve_profile(&Url::parse("https://soundcloud.com/artist/spotlight").unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(spotlight[0].id, "1");
        assert_eq!(spotlight.len(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn empty_likes_return_an_empty_collection() {
        let (origin, _) = serve(|_, path, _| match path {
            "/resolve" => Reply::body(200, "application/json", r#"{"kind":"user","id":7}"#),
            "/users/7/likes" => Reply::body(200, "application/json", r#"{"collection":[]}"#),
            other => panic!("unexpected path {other}"),
        })
        .await;
        let provider = SoundCloud::with_origins(origin.clone(), origin);
        *provider.cached_id.lock().unwrap() = Some("0123456789abcdef0123456789abcdef".into());
        let tracks = provider
            .resolve_profile(&Url::parse("https://soundcloud.com/artist/likes").unwrap())
            .await
            .unwrap()
            .unwrap();
        assert!(tracks.is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn missing_profiles_and_foreign_pagination_fail() {
        let (missing, _) = serve(|_, path, _| match path {
            "/resolve" => Reply::body(404, "application/json", r#"{"error":"not found"}"#),
            other => panic!("unexpected path {other}"),
        })
        .await;
        let provider = SoundCloud::with_origins(missing.clone(), missing);
        *provider.cached_id.lock().unwrap() = Some("0123456789abcdef0123456789abcdef".into());
        let err = provider
            .resolve_profile(&Url::parse("https://soundcloud.com/missing/likes").unwrap())
            .await
            .unwrap_err();
        assert!(matches!(err, Failure::NotFound));

        let (foreign, _) = serve(|_, path, _| match path {
            "/resolve" => Reply::body(200, "application/json", r#"{"kind":"user","id":7}"#),
            "/users/7/likes" => Reply::body(
                200,
                "application/json",
                r#"{"collection":[{"kind":"track","id":1,"title":"One"}],"next_href":"https://evil.example/users/7/likes?offset=2"}"#,
            ),
            other => panic!("unexpected path {other}"),
        })
        .await;
        let provider = SoundCloud::with_origins(foreign.clone(), foreign);
        *provider.cached_id.lock().unwrap() = Some("0123456789abcdef0123456789abcdef".into());
        let err = provider
            .resolve_profile(&Url::parse("https://soundcloud.com/artist/likes").unwrap())
            .await
            .unwrap_err();
        assert!(matches!(err, Failure::Unavailable));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn private_profile_feeds_fail_without_a_partial_collection() {
        let (origin, _) = serve(|_, path, _| match path {
            "/resolve" => Reply::body(200, "application/json", r#"{"kind":"user","id":7}"#),
            "/users/7/tracks" => Reply::body(403, "application/json", r#"{"error":"forbidden"}"#),
            "/" => Reply::body(
                200,
                "text/html",
                r#"<script src="/assets/app.js"></script>"#,
            ),
            "/assets/app.js" => Reply::body(
                200,
                "text/javascript",
                r#"client_id:"0123456789abcdef0123456789abcdef""#,
            ),
            other => panic!("unexpected path {other}"),
        })
        .await;
        let provider = SoundCloud::with_origins(origin.clone(), origin);
        *provider.cached_id.lock().unwrap() = Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into());
        let err = provider
            .resolve_profile(&Url::parse("https://soundcloud.com/artist/tracks").unwrap())
            .await
            .unwrap_err();
        assert!(matches!(err, Failure::Unavailable));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn likes_are_rejected_as_tracks_before_any_request() {
        let (origin, hits) = serve(|_, path, _| panic!("unexpected request {path}")).await;
        let provider = SoundCloud::with_origins(origin.clone(), origin);
        let url = Url::parse("https://soundcloud.com/artist/likes").unwrap();
        let err = provider.metadata(&url, None).await.unwrap_err();
        assert!(matches!(
            err,
            volna_core::ResolveError::UnsupportedPath("soundcloud_unsupported_path")
        ));
        assert!(hits.lock().unwrap().is_empty());
        assert!(provider.resolve_playlist(&url).await.unwrap().is_none());
        assert!(
            provider
                .resolve_profile(&Url::parse("https://soundcloud.com/artist").unwrap())
                .await
                .unwrap()
                .is_none()
        );
    }
}
