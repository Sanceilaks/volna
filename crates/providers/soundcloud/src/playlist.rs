//! Set metadata, including track stubs in large sets.

use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

use futures_util::{StreamExt, TryStreamExt, stream};
use regex::Regex;
use serde::Deserialize;
use serde_json::Value;
use url::Url;
use volna_core::Metadata;

use super::{
    SoundCloud,
    error::Failure,
    link::{Host, classify_host, player_url},
    track::Wire,
    upstream::{fetch_api, resolve_url},
};

const HYDRATION_CONCURRENCY: usize = 8;

impl SoundCloud {
    pub(super) async fn resolve_playlist(
        &self,
        url: &Url,
    ) -> Result<Option<Vec<Metadata>>, Failure> {
        Ok(self.resolve_set(url).await?.map(|(_, tracks)| tracks))
    }

    pub(super) async fn resolve_set(
        &self,
        url: &Url,
    ) -> Result<Option<(String, Vec<Metadata>)>, Failure> {
        let Some(page) = playlist_url(url)? else {
            return Ok(None);
        };
        let bytes = fetch_api(
            &self.api,
            &self.api_base,
            &self.web,
            &self.web_base,
            &self.cached_id,
            |id| resolve_url(&self.api_base, page.as_str(), id),
        )
        .await?;
        let playlist: Playlist =
            serde_json::from_slice(&bytes).map_err(|_| Failure::BadResponse)?;
        if playlist.kind != "playlist" {
            return Err(Failure::UnsupportedPath);
        }
        if playlist.track_count != playlist.tracks.len() || playlist.tracks.len() > 10_000 {
            return Err(Failure::BadResponse);
        }
        let mut entries = Vec::with_capacity(playlist.tracks.len());
        let mut seen = HashSet::new();
        let mut missing = Vec::new();
        for track in playlist.tracks {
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
        let secret = page
            .query_pairs()
            .find(|(key, _)| key == "secret_token")
            .map(|(_, value)| value.into_owned());
        let secret = secret.as_deref();
        // These futures borrow this request: cancellation drops all in-flight reads.
        let hydrated: HashMap<u64, Metadata> = stream::iter(missing)
            .map(|id| async move {
                self.hydrate_track(id, secret)
                    .await
                    .map(|metadata| (id, metadata))
            })
            .buffer_unordered(HYDRATION_CONCURRENCY)
            .try_collect()
            .await?;
        let tracks = entries
            .into_iter()
            .map(|entry| match entry {
                Entry::Ready(metadata) => Ok(metadata),
                // Repeated entries need independently owned metadata in the output.
                Entry::Stub(id) => {
                    let metadata = hydrated.get(&id).ok_or(Failure::BadResponse)?;
                    Ok(Metadata {
                        id: metadata.id.clone(),
                        source: metadata.source,
                        title: metadata.title.clone(),
                        artist: metadata.artist.clone(),
                        duration_ms: metadata.duration_ms,
                        artwork_url: metadata.artwork_url.clone(),
                    })
                }
            })
            .collect::<Result<_, _>>()?;
        Ok(Some((
            playlist.title.unwrap_or_else(|| "SoundCloud set".into()),
            tracks,
        )))
    }

    pub(super) async fn hydrate_track(
        &self,
        id: u64,
        secret: Option<&str>,
    ) -> Result<Metadata, Failure> {
        let bytes = fetch_api(
            &self.api,
            &self.api_base,
            &self.web,
            &self.web_base,
            &self.cached_id,
            |client_id| {
                let mut endpoint = self.api_base.clone();
                endpoint.set_path(&format!("/tracks/{id}"));
                endpoint.set_query(None);
                endpoint
                    .query_pairs_mut()
                    .append_pair("client_id", client_id);
                if let Some(secret) = secret {
                    endpoint
                        .query_pairs_mut()
                        .append_pair("secret_token", secret);
                }
                Ok(endpoint)
            },
        )
        .await?;
        let wire: Wire = serde_json::from_slice(&bytes).map_err(|_| Failure::BadResponse)?;
        wire.into_metadata()
    }
}

enum Entry {
    Ready(Metadata),
    Stub(u64),
}

#[derive(Deserialize)]
struct Playlist {
    kind: String,
    title: Option<String>,
    track_count: usize,
    tracks: Vec<Value>,
}

fn playlist_url(url: &Url) -> Result<Option<Url>, Failure> {
    static SET_PATH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A/+[^/]+/sets/[^/]+/*\z").expect("SoundCloud set path pattern")
    });
    static API_PATH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A/+playlists/[0-9]+/*\z").expect("SoundCloud playlist API path pattern")
    });
    let host = url.host_str().and_then(classify_host);
    if matches!(host, Some(Host::Player)) {
        return playlist_url(&player_url(url)?);
    }
    let valid = (matches!(host, Some(Host::Web)) && SET_PATH.is_match(url.path()))
        || (matches!(host, Some(Host::Api)) && API_PATH.is_match(url.path()));
    if !valid {
        return Ok(None);
    }
    let mut page = url.clone();
    page.set_fragment(None);
    Ok(Some(page))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::{Reply, serve};

    #[test]
    fn matches_only_complete_playlist_hosts_and_paths() {
        for input in [
            "https://soundcloud.com/artist/sets/ep",
            "https://www.soundcloud.com/artist/sets/ep/",
            "https://m.soundcloud.com/artist/sets/ep?si=copy",
            "https://api.soundcloud.com/playlists/123",
            "https://api-v2.soundcloud.com/playlists/123/",
        ] {
            assert!(
                playlist_url(&Url::parse(input).unwrap()).unwrap().is_some(),
                "{input}"
            );
        }
        for input in [
            "https://soundcloud.com.evil.example/artist/sets/ep",
            "https://evilsoundcloud.com/artist/sets/ep",
            "https://api.soundcloud.com.evil.example/playlists/123",
            "https://soundcloud.com/artist/sets/",
            "https://soundcloud.com/artist/sets/ep/extra",
            "https://soundcloud.com/artist//sets/ep",
            "https://api.soundcloud.com/playlists/123extra",
            "https://api.soundcloud.com/playlists/１２３",
            "https://api.soundcloud.com/playlists/123/extra",
        ] {
            assert!(
                playlist_url(&Url::parse(input).unwrap()).unwrap().is_none(),
                "{input}"
            );
        }
        for target in [
            "https://soundcloud.com.evil.example/artist/sets/ep",
            "https://user:pass@soundcloud.com/artist/sets/ep",
            "https://soundcloud.com:8443/artist/sets/ep",
            "ftp://soundcloud.com/artist/sets/ep",
            "https://w.soundcloud.com/player/",
        ] {
            let mut url = Url::parse("https://w.soundcloud.com/player/").unwrap();
            url.query_pairs_mut().append_pair("url", target);
            assert!(playlist_url(&url).is_err(), "{target}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn hydrates_stubs_in_playlist_order() {
        let (origin, hits) = serve(|_, path, _| match path {
            "/" => Reply::body(200, "text/html", r#"<script src="/assets/app.js"></script>"#),
            "/assets/app.js" => Reply::body(200, "text/javascript", r#"client_id:"0123456789abcdef0123456789abcdef""#),
            "/resolve" => Reply::body(200, "application/json", r#"{"kind":"playlist","track_count":3,"tracks":[{"id":2},{"kind":"track","id":1,"title":"First"},{"id":2}]}"#),
            "/tracks/2" => Reply::body(200, "application/json", r#"{"kind":"track","id":2,"title":"Second"}"#),
            _ => panic!("unexpected path {path}"),
        }).await;
        let provider = SoundCloud::with_origins(origin.clone(), origin);
        let url = Url::parse("https://soundcloud.com/artist/sets/ep").unwrap();
        let tracks = provider.resolve_playlist(&url).await.unwrap().unwrap();
        assert_eq!(
            tracks
                .iter()
                .map(|track| track.id.as_str())
                .collect::<Vec<_>>(),
            ["2", "1", "2"]
        );
        assert_eq!(
            hits.lock()
                .unwrap()
                .iter()
                .filter(|hit| hit.path == "/tracks/2")
                .count(),
            1
        );
    }

    #[test]
    fn short_link_embed_falls_through_to_track_resolution() {
        let url = Url::parse(
            "https://w.soundcloud.com/player/?url=https%3A%2F%2Fon.soundcloud.com%2Fabc",
        )
        .unwrap();
        assert!(playlist_url(&url).unwrap().is_none());
        assert_eq!(
            crate::link::Target::parse(&url).unwrap().page,
            "https://on.soundcloud.com/abc"
        );
    }

    #[test]
    fn rejects_invalid_player_paths() {
        for path in ["/", "/other/", "/player/extra"] {
            let mut url = Url::parse("https://w.soundcloud.com").unwrap();
            url.set_path(path);
            url.query_pairs_mut()
                .append_pair("url", "https://api.soundcloud.com/playlists/123");
            assert!(playlist_url(&url).is_err(), "{path}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn forwards_outer_embed_secret_to_resolve_and_hydration() {
        let (origin, hits) = serve(|origin, path, query| {
            let mut request = origin.clone();
            request.set_query(Some(query));
            match path {
                "/resolve" => {
                    let page = request
                        .query_pairs()
                        .find(|(key, _)| key == "url")
                        .unwrap()
                        .1
                        .into_owned();
                    let page = Url::parse(&page).unwrap();
                    assert_eq!(
                        page.as_str(),
                        "https://api.soundcloud.com/playlists/123?secret_token=s-test"
                    );
                    Reply::body(
                        200,
                        "application/json",
                        r#"{"kind":"playlist","track_count":1,"tracks":[{"id":2}]}"#,
                    )
                }
                "/tracks/2" => {
                    assert!(
                        request
                            .query_pairs()
                            .any(|(key, value)| key == "secret_token" && value == "s-test")
                    );
                    Reply::body(
                        200,
                        "application/json",
                        r#"{"kind":"track","id":2,"title":"Private"}"#,
                    )
                }
                _ => panic!("unexpected path {path}"),
            }
        })
        .await;
        let provider = SoundCloud::with_origins(origin.clone(), origin);
        *provider.cached_id.lock().unwrap() = Some("0123456789abcdef0123456789abcdef".into());
        let url = Url::parse(
            "https://w.soundcloud.com/player/?url=https%3A%2F%2Fapi.soundcloud.com%2Fplaylists%2F123&secret_token=s-test",
        ).unwrap();
        let tracks = provider.resolve_playlist(&url).await.unwrap().unwrap();
        assert_eq!(tracks[0].title, "Private");
        let paths: Vec<_> = hits
            .lock()
            .unwrap()
            .iter()
            .map(|hit| hit.path.clone())
            .collect();
        assert_eq!(paths, ["/resolve", "/tracks/2"]);
    }

    #[test]
    fn rejects_foreign_embed_destinations() {
        let url = Url::parse(
            "https://w.soundcloud.com/player/?url=https%3A%2F%2Fevil.example%2Fartist%2Fsets%2Fep",
        )
        .unwrap();
        assert!(playlist_url(&url).is_err());
        assert!(
            playlist_url(&Url::parse("https://soundcloud.com/artist/track").unwrap())
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn hydrates_concurrently_with_a_limit_and_restores_order() {
        use std::time::Duration;
        use tokio::sync::{mpsc, oneshot};

        let (started, mut requests) = mpsc::unbounded_channel();
        let (origin, hits) = serve(move |_, path, _| {
            if path == "/resolve" {
                let tracks: Vec<_> = (1..=10).map(|id| serde_json::json!({"id": id})).collect();
                return Reply::body(
                    200,
                    "application/json",
                    serde_json::json!({
                        "kind": "playlist", "track_count": 10, "tracks": tracks,
                    })
                    .to_string(),
                );
            }
            let id: u64 = path.strip_prefix("/tracks/").unwrap().parse().unwrap();
            let (release, ready) = oneshot::channel();
            started.send((id, release)).unwrap();
            Reply::body(
                200,
                "application/json",
                serde_json::json!({
                    "kind": "track", "id": id, "title": format!("Track {id}"),
                })
                .to_string(),
            )
            .when_ready(ready)
        })
        .await;
        let provider = SoundCloud::with_origins(origin.clone(), origin);
        *provider.cached_id.lock().unwrap() = Some("0123456789abcdef0123456789abcdef".into());
        let resolve = tokio::spawn(async move {
            provider
                .resolve_playlist(&Url::parse("https://soundcloud.com/artist/sets/ep").unwrap())
                .await
        });

        tokio::time::timeout(Duration::from_secs(5), async {
            let mut pending = Vec::new();
            // No response is released until the whole first batch is in flight.
            for _ in 0..8 {
                pending.push(requests.recv().await.unwrap());
            }
            assert!(requests.try_recv().is_err());
            // Complete the batch backwards; each completion opens only one slot.
            for _ in 0..2 {
                pending.pop().unwrap().1.send(()).unwrap();
                let next = requests.recv().await.unwrap();
                assert!(matches!(next.0, 9 | 10));
                assert!(requests.try_recv().is_err());
                pending.insert(0, next);
            }
            for (_, release) in pending.into_iter().rev() {
                release.send(()).unwrap();
            }
            let tracks = resolve.await.unwrap().unwrap().unwrap();
            let ids: Vec<_> = tracks.iter().map(|track| track.id.as_str()).collect();
            assert_eq!(ids, ["1", "2", "3", "4", "5", "6", "7", "8", "9", "10"]);
            assert_eq!(
                hits.lock()
                    .unwrap()
                    .iter()
                    .filter(|hit| hit.path.starts_with("/tracks/"))
                    .count(),
                10
            );
        })
        .await
        .expect("hydration must make progress without serial requests");
    }
}
