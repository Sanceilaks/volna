//! Set metadata, including track stubs in large sets.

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
    if matches!(
        url.host_str(),
        Some("w.soundcloud.com" | "player.soundcloud.com" | "p.soundcloud.com")
    ) {
        let Some((_, inner)) = url.query_pairs().find(|(key, _)| key == "url") else {
            return Ok(None);
        };
        let inner = Url::parse(&inner).map_err(|_| Failure::UnsupportedPath)?;
        if !matches!(inner.scheme(), "http" | "https")
            || !inner.username().is_empty()
            || inner.password().is_some()
            || inner.port().is_some()
            || !matches!(
                inner.host_str(),
                Some(
                    "soundcloud.com"
                        | "www.soundcloud.com"
                        | "m.soundcloud.com"
                        | "api.soundcloud.com"
                        | "api-v2.soundcloud.com"
                )
            )
        {
            return Err(Failure::UnsupportedPath);
        }
        return playlist_url(&inner);
    }
    let parts: Vec<_> = url.path().trim_matches('/').split('/').collect();
    let valid = match (url.host_str(), parts.as_slice()) {
        (
            Some("soundcloud.com" | "www.soundcloud.com" | "m.soundcloud.com"),
            [user, "sets", title],
        ) => !user.is_empty() && !title.is_empty(),
        (Some("api.soundcloud.com" | "api-v2.soundcloud.com"), ["playlists", id]) => {
            !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())
        }
        _ => false,
    };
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
