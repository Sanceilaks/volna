//! Request-scoped catalog playlist lookup.

use http::HeaderValue;
use serde::Deserialize;
use url::Url;
use volna_core::{Metadata, ResolveError};

use super::{YandexMusic, authorization, error::Failure, track::Track, upstream};

const PLAYLIST_BODY_LIMIT: usize = 8 * 1024 * 1024;

impl YandexMusic {
    pub(super) async fn resolve_playlist(
        &self,
        url: &Url,
        credential: Option<&HeaderValue>,
    ) -> Result<Option<Vec<Metadata>>, ResolveError> {
        let Some((user, kind)) = playlist_path(url)? else {
            return Ok(None);
        };
        let authorization = authorization(credential)?;
        let result = async {
            let mut endpoint = self.base.clone();
            endpoint.set_query(None);
            endpoint.set_fragment(None);
            endpoint
                .path_segments_mut()
                .map_err(|_| Failure::BadResponse)?
                .clear()
                .extend(["users", user, "playlists", kind]);
            let response =
                upstream::with_catalog_headers(self.catalog.get(endpoint), authorization)
                    .send()
                    .await
                    .map_err(upstream::redacted_transport_failure)?;
            if !response.status().is_success() {
                return Err(upstream::status_failure(response.status()));
            }
            let bytes = upstream::read_limited(
                response,
                PLAYLIST_BODY_LIMIT,
                upstream::redacted_transport_failure,
            )
            .await?;
            parse(&bytes)
        }
        .await;
        result.map(Some).map_err(Failure::into_resolve)
    }
}

fn playlist_path(url: &Url) -> Result<Option<(&str, &str)>, ResolveError> {
    let segments: Vec<_> = url.path().trim_end_matches('/').split('/').collect();
    if !segments.contains(&"playlists") {
        return Ok(None);
    }
    match segments.as_slice() {
        ["", "users", user, "playlists", kind]
            if !user.is_empty()
                && !kind.is_empty()
                && kind.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            Ok(Some((user, kind)))
        }
        _ => Err(ResolveError::UnsupportedPath("yandex_unsupported_path")),
    }
}

#[derive(Deserialize)]
struct Envelope {
    result: Playlist,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Playlist {
    track_count: usize,
    tracks: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    track: Option<Track>,
}

fn parse(bytes: &[u8]) -> Result<Vec<Metadata>, Failure> {
    let envelope: Envelope = serde_json::from_slice(bytes).map_err(|_| Failure::BadResponse)?;
    if envelope.result.track_count != envelope.result.tracks.len() {
        return Err(Failure::BadResponse);
    }
    envelope
        .result
        .tracks
        .into_iter()
        .filter_map(|entry| entry.track)
        .map(Track::into_metadata)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_ordered_tracks_and_rejects_truncated_catalogs() {
        let tracks = parse(br#"{"result":{"trackCount":3,"tracks":[{"track":{"id":"2","title":"Second","durationMs":1200}},{"track":null},{"track":{"id":1,"title":"First"}}]}}"#).unwrap();
        assert_eq!(
            tracks
                .iter()
                .map(|track| track.id.as_str())
                .collect::<Vec<_>>(),
            ["2", "1"]
        );
        assert_eq!(tracks[0].duration_ms, Some(1200));
        assert!(parse(br#"{"result":{"trackCount":2,"tracks":[]}}"#).is_err());
        assert!(
            parse(br#"{"result":{"trackCount":0,"tracks":[]}}"#)
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn playlist_requires_a_request_token() {
        let provider = YandexMusic::new();
        let url = Url::parse("https://music.yandex.ru/users/listener/playlists/42").unwrap();
        assert!(matches!(
            provider.resolve_playlist(&url, None).await,
            Err(ResolveError::CredentialsRequired("yandex_token_required"))
        ));
        assert!(
            playlist_path(
                &Url::parse("https://music.yandex.ru/users/u/playlists/not-a-number").unwrap()
            )
            .is_err()
        );
    }
}
