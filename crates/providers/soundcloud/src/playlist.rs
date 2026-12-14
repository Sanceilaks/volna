//! Set metadata, including track stubs in large sets.

use std::sync::LazyLock;

use regex::Regex;
use serde::Deserialize;
use serde_json::Value;
use url::Url;
use volna_core::Metadata;

use super::{
    SoundCloud,
    error::Failure,
    track::track_from_payload,
    upstream::{fetch_api, resolve_url},
};

impl SoundCloud {
    pub(super) async fn resolve_playlist(
        &self,
        url: &Url,
    ) -> Result<Option<Vec<Metadata>>, Failure> {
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
        if playlist.track_count != playlist.tracks.len() {
            return Err(Failure::BadResponse);
        }
        let mut tracks = Vec::new();
        for mut track in playlist.tracks {
            if track.get("title").is_none() {
                let id = track
                    .get("id")
                    .and_then(Value::as_u64)
                    .ok_or(Failure::BadResponse)?;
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
                        if let Some((_, secret)) =
                            page.query_pairs().find(|(key, _)| key == "secret_token")
                        {
                            endpoint
                                .query_pairs_mut()
                                .append_pair("secret_token", &secret);
                        }
                        Ok(endpoint)
                    },
                )
                .await?;
                track = serde_json::from_slice(&bytes).map_err(|_| Failure::BadResponse)?;
            }
            let bytes = serde_json::to_vec(&track).map_err(|_| Failure::BadResponse)?;
            tracks.push(track_from_payload(&bytes, &self.api_base)?.metadata);
        }
        Ok(Some(tracks))
    }
}

#[derive(Deserialize)]
struct Playlist {
    kind: String,
    track_count: usize,
    tracks: Vec<Value>,
}

fn playlist_url(url: &Url) -> Result<Option<Url>, Failure> {
    static PLAYER_HOST: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A(?:w|player|p)\.soundcloud\.com\z").expect("SoundCloud player host pattern")
    });
    static SOURCE_HOST: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A(?:(?:www|m|api|api-v2)\.)?soundcloud\.com\z")
            .expect("SoundCloud source host pattern")
    });
    static WEB_HOST: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A(?:(?:www|m)\.)?soundcloud\.com\z").expect("SoundCloud website host pattern")
    });
    static API_HOST: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A(?:api|api-v2)\.soundcloud\.com\z").expect("SoundCloud API host pattern")
    });
    static SET_PATH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A/+[^/]+/sets/[^/]+/*\z").expect("SoundCloud set path pattern")
    });
    static API_PATH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A/+playlists/[0-9]+/*\z").expect("SoundCloud playlist API path pattern")
    });
    if url
        .host_str()
        .is_some_and(|host| PLAYER_HOST.is_match(host))
    {
        let Some((_, inner)) = url.query_pairs().find(|(key, _)| key == "url") else {
            return Ok(None);
        };
        let inner = Url::parse(&inner).map_err(|_| Failure::UnsupportedPath)?;
        if !matches!(inner.scheme(), "http" | "https")
            || !inner.username().is_empty()
            || inner.password().is_some()
            || inner.port().is_some()
            || !inner
                .host_str()
                .is_some_and(|host| SOURCE_HOST.is_match(host))
        {
            return Err(Failure::UnsupportedPath);
        }
        return playlist_url(&inner);
    }
    let host = url.host_str().unwrap_or_default();
    let valid = (WEB_HOST.is_match(host) && SET_PATH.is_match(url.path()))
        || (API_HOST.is_match(host) && API_PATH.is_match(url.path()));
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
        let (origin, _) = serve(|_, path, _| match path {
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
}
