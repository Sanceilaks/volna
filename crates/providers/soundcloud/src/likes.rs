//! Public profile likes as an ordered metadata collection.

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

impl SoundCloud {
    pub(super) async fn resolve_likes(&self, url: &Url) -> Result<Option<Vec<Metadata>>, Failure> {
        let Some(profile) = likes_profile(url)? else {
            return Ok(None);
        };
        let user_id = self.likes_user_id(&profile).await?;
        let mut endpoint = self.likes_endpoint(user_id)?;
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
            let page: LikesPage =
                serde_json::from_slice(&bytes).map_err(|_| Failure::BadResponse)?;
            self.append_likes(&mut tracks, page.collection).await?;
            let Some(next) = page.next_href.filter(|href| !href.is_empty()) else {
                return Ok(Some(tracks));
            };
            endpoint = self.next_likes_page(&next)?;
        }
        Err(Failure::BadResponse)
    }

    async fn likes_user_id(&self, profile: &Url) -> Result<u64, Failure> {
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

    fn likes_endpoint(&self, user_id: u64) -> Result<Url, Failure> {
        let mut endpoint = self.api_base.clone();
        endpoint.set_path(&format!("/users/{user_id}/likes"));
        endpoint.set_query(None);
        endpoint
            .query_pairs_mut()
            .append_pair("limit", &PAGE_LIMIT.to_string())
            .append_pair("linked_partitioning", "1");
        Ok(endpoint)
    }

    fn next_likes_page(&self, href: &str) -> Result<Url, Failure> {
        let next = self.api_base.join(href).map_err(|_| Failure::BadResponse)?;
        if !same_origin(&self.api_base, &next) {
            return Err(Failure::Unavailable);
        }
        Ok(next)
    }

    async fn append_likes(
        &self,
        tracks: &mut Vec<Metadata>,
        collection: Vec<Value>,
    ) -> Result<(), Failure> {
        let mut entries = Vec::new();
        let mut missing = Vec::new();
        let mut seen = HashSet::new();
        for item in collection {
            let Some(track) = liked_track(item)? else {
                continue;
            };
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
        let hydrated: HashMap<u64, Metadata> = stream::iter(missing)
            .map(|id| async move {
                self.hydrate_track(id, None)
                    .await
                    .map(|metadata| (id, metadata))
            })
            .buffer_unordered(HYDRATION_CONCURRENCY)
            .try_collect()
            .await?;
        for entry in entries {
            tracks.push(match entry {
                Entry::Ready(metadata) => metadata,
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
struct LikesPage {
    collection: Vec<Value>,
    next_href: Option<String>,
}

fn likes_profile(url: &Url) -> Result<Option<Url>, Failure> {
    if !matches!(url.host_str().and_then(classify_host), Some(Host::Web)) {
        return Ok(None);
    }
    let parts: Vec<&str> = url
        .path()
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    match parts.as_slice() {
        [user, "likes"] if is_profile(user) => {
            let mut profile = url.clone();
            profile.set_path(&format!("/{user}"));
            profile.set_query(None);
            profile.set_fragment(None);
            Ok(Some(profile))
        }
        [_, "likes", ..] => Err(Failure::UnsupportedPath),
        _ => Ok(None),
    }
}

fn is_profile(segment: &str) -> bool {
    !segment.is_empty() && segment != "." && segment != ".."
}

fn liked_track(item: Value) -> Result<Option<Value>, Failure> {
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
    if item.get("kind").and_then(Value::as_str) == Some("like") {
        return Ok(None);
    }
    Err(Failure::BadResponse)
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
    fn matches_only_public_profile_likes_links() {
        for input in [
            "https://soundcloud.com/artist/likes",
            "https://www.soundcloud.com/artist/likes/",
            "https://m.soundcloud.com/artist/likes?si=copy",
        ] {
            assert!(
                likes_profile(&Url::parse(input).unwrap())
                    .unwrap()
                    .is_some(),
                "{input}"
            );
        }
        for input in [
            "https://soundcloud.com/artist/track",
            "https://soundcloud.com/artist/sets/ep",
            "https://api.soundcloud.com/users/1/likes",
            "https://soundcloud.com.evil.example/artist/likes",
        ] {
            assert!(
                likes_profile(&Url::parse(input).unwrap())
                    .unwrap()
                    .is_none(),
                "{input}"
            );
        }
        assert!(
            likes_profile(&Url::parse("https://soundcloud.com/likes").unwrap())
                .unwrap()
                .is_none()
        );
        for input in [
            "https://soundcloud.com/artist/likes/tracks",
            "https://soundcloud.com/artist/likes/extra",
        ] {
            assert!(
                likes_profile(&Url::parse(input).unwrap()).is_err(),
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
            .resolve_likes(&Url::parse("https://soundcloud.com/artist/likes").unwrap())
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
            .resolve_likes(&Url::parse("https://soundcloud.com/artist/likes").unwrap())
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
            .resolve_likes(&Url::parse("https://soundcloud.com/missing/likes").unwrap())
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
            .resolve_likes(&Url::parse("https://soundcloud.com/artist/likes").unwrap())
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
    }
}
