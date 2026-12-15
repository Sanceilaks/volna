//! Bounded metadata-only discovery against the approved catalog origin.

use http::HeaderValue;
use serde_json::Value;
use url::Url;
use volna_core::{Album, ResolveError, SearchQuery, SearchTrack};

use super::{YandexMusic, authorization, error::Failure, track::Track, upstream};

const BAD: ResolveError = ResolveError::Upstream("yandex_bad_response");
const MAX_TRACKS: usize = 10_000;

impl YandexMusic {
    async fn catalog_json(
        &self,
        endpoint: Url,
        credential: Option<&HeaderValue>,
    ) -> Result<Value, ResolveError> {
        let response =
            upstream::with_catalog_headers(self.catalog.get(endpoint), authorization(credential)?)
                .send()
                .await
                .map_err(upstream::redacted_transport_failure)
                .map_err(Failure::into_resolve)?;
        if !response.status().is_success() {
            return Err(upstream::status_failure(response.status()).into_resolve());
        }
        let bytes = upstream::read_limited(
            response,
            8 * 1024 * 1024,
            upstream::redacted_transport_failure,
        )
        .await
        .map_err(Failure::into_resolve)?;
        serde_json::from_slice(&bytes).map_err(|_| BAD)
    }

    pub(super) async fn discover(
        &self,
        query: &SearchQuery,
        credential: Option<&HeaderValue>,
    ) -> Result<Vec<SearchTrack>, ResolveError> {
        let mut endpoint = self.base.clone();
        endpoint.set_path("/search");
        endpoint
            .query_pairs_mut()
            .append_pair("text", query.query())
            .append_pair("type", "track")
            .append_pair("page", "0")
            .append_pair("page-size", &query.limit().to_string());
        let mut value = self.catalog_json(endpoint, credential).await?;
        let result = value
            .get_mut("result")
            .filter(|result| result.is_object())
            .ok_or(BAD)?;
        // The API omits `tracks` for a successful empty search.
        if result.get("tracks").is_none() {
            return if result.get("type").and_then(Value::as_str) == Some("track")
                && result.get("text").and_then(Value::as_str).is_some()
            {
                Ok(Vec::new())
            } else {
                Err(BAD)
            };
        }
        let tracks = result.get_mut("tracks").ok_or(BAD)?;
        let rows = tracks
            .get_mut("results")
            .and_then(Value::as_array_mut)
            .ok_or(BAD)?;
        rows.iter_mut()
            .take(query.limit())
            .filter(|row| row.get("available").and_then(Value::as_bool) != Some(false))
            .map(|row| search_track(row.take()))
            .collect()
    }

    pub(super) async fn resolve_album(
        &self,
        url: &Url,
        credential: Option<&HeaderValue>,
    ) -> Result<Option<Album>, ResolveError> {
        let parts: Vec<_> = url.path().trim_end_matches('/').split('/').collect();
        if parts.get(1) != Some(&"album") || parts.len() > 3 {
            return Ok(None);
        }
        let ["", "album", id] = parts.as_slice() else {
            return Err(ResolveError::UnsupportedPath("yandex_unsupported_path"));
        };
        if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(ResolveError::UnsupportedPath("yandex_unsupported_path"));
        }
        let mut endpoint = self.base.clone();
        endpoint.set_path(&format!("/albums/{id}/with-tracks"));
        let value = self.catalog_json(endpoint, credential).await?;
        parse_album(value).map(Some)
    }
}

fn search_track(value: Value) -> Result<SearchTrack, ResolveError> {
    let track: Track = serde_json::from_value(value).map_err(|_| BAD)?;
    let metadata = track.into_metadata().map_err(Failure::into_resolve)?;
    // Track IDs are path components, not arbitrary URLs.
    if metadata.id.is_empty() || !metadata.id.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(BAD);
    }
    Ok(SearchTrack {
        url: format!("https://music.yandex.ru/track/{}", metadata.id),
        metadata,
    })
}

fn parse_album(mut value: Value) -> Result<Album, ResolveError> {
    let result = value.get_mut("result").ok_or(BAD)?;
    if result.is_null() {
        return Err(ResolveError::NotFound("yandex_not_found"));
    }
    if result.get("available").and_then(Value::as_bool) == Some(false) {
        return Err(ResolveError::NotFound("yandex_album_unavailable"));
    }
    let name = result
        .get("title")
        .and_then(Value::as_str)
        .filter(|title| !title.trim().is_empty())
        .ok_or(BAD)?
        .to_owned();
    let count = result
        .get("trackCount")
        .and_then(Value::as_u64)
        .ok_or(BAD)?;
    let volumes = result
        .get_mut("volumes")
        .and_then(Value::as_array_mut)
        .ok_or(BAD)?;
    let total = volumes.iter().try_fold(0_usize, |count, volume| {
        count
            .checked_add(volume.as_array().ok_or(BAD)?.len())
            .ok_or(BAD)
    })?;
    if total > MAX_TRACKS || u64::try_from(total).ok() != Some(count) {
        return Err(ResolveError::Upstream("yandex_album_incomplete"));
    }
    let mut tracks = Vec::new();
    for volume in volumes {
        for row in volume.as_array_mut().ok_or(BAD)? {
            if row.get("available").and_then(Value::as_bool) != Some(false) {
                tracks.push(search_track(row.take())?);
            }
        }
    }
    Ok(Album { name, tracks })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn albums_distinguish_missing_unavailable_malformed_and_oversized_catalogs() {
        for (value, code) in [
            (serde_json::json!({"result":null}), "yandex_not_found"),
            (
                serde_json::json!({"result":{"available":false}}),
                "yandex_album_unavailable",
            ),
            (serde_json::json!({}), "yandex_bad_response"),
            (
                serde_json::json!({"result":{"title":"Bad","trackCount":1,"volumes":[null]}}),
                "yandex_bad_response",
            ),
            (
                serde_json::json!({"result":{"title":"Bad","trackCount":1,"volumes":[[{"id":"../private","title":"Bad"}]]}}),
                "yandex_bad_response",
            ),
            (
                serde_json::json!({"result":{"title":"Large","trackCount":10001,"volumes":[vec![serde_json::json!({"id":1,"title":"Track"});10001]]}}),
                "yandex_album_incomplete",
            ),
        ] {
            assert_eq!(parse_album(value).unwrap_err().code(), code);
        }
    }

    #[test]
    fn albums_preserve_disc_order_repeats_and_reject_incomplete_catalogs() {
        let value = serde_json::json!({"result":{"title":"Альбом","trackCount":4,"volumes":[
            [{"id":2,"title":"Second"},{"id":1,"title":"First"}],
            [{"id":2,"title":"Second"},{"id":3,"available":false}]
        ]}});
        let album = parse_album(value.clone()).unwrap();
        assert_eq!(
            album
                .tracks
                .iter()
                .map(|track| track.metadata.id.as_str())
                .collect::<Vec<_>>(),
            ["2", "1", "2"]
        );
        assert_eq!(album.tracks[0].url, "https://music.yandex.ru/track/2");
        let mut incomplete = value;
        incomplete["result"]["trackCount"] = 5.into();
        assert_eq!(
            parse_album(incomplete).unwrap_err().code(),
            "yandex_album_incomplete"
        );
        assert!(
            parse_album(
                serde_json::json!({"result":{"title":"Empty","trackCount":0,"volumes":[]}})
            )
            .unwrap()
            .tracks
            .is_empty()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn discovery_requires_request_credentials() {
        let provider = YandexMusic::new();
        assert_eq!(
            provider
                .discover(&SearchQuery::new("Музыка", 10).unwrap(), None)
                .await
                .unwrap_err()
                .code(),
            "yandex_token_required"
        );
        assert_eq!(
            provider
                .resolve_album(
                    &Url::parse("https://music.yandex.ru/album/42").unwrap(),
                    None
                )
                .await
                .unwrap_err()
                .code(),
            "yandex_token_required"
        );
    }
}
