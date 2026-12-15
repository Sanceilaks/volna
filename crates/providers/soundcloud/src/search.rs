//! One bounded public track search page; no media endpoints are opened.

use serde_json::Value;
use volna_core::{ResolveError, SearchQuery, SearchTrack};

use super::{SoundCloud, error::Failure, track::Wire, upstream::fetch_api};

impl SoundCloud {
    pub(super) async fn discover(
        &self,
        query: &SearchQuery,
    ) -> Result<Vec<SearchTrack>, ResolveError> {
        let bytes = fetch_api(
            &self.api,
            &self.api_base,
            &self.web,
            &self.web_base,
            &self.cached_id,
            |id| {
                let mut endpoint = self.api_base.clone();
                endpoint.set_path("/search/tracks");
                endpoint.set_query(None);
                endpoint
                    .query_pairs_mut()
                    .append_pair("client_id", id)
                    .append_pair("q", query.query())
                    .append_pair("limit", &query.limit().to_string())
                    .append_pair("offset", "0");
                Ok(endpoint)
            },
        )
        .await
        .map_err(Failure::into_resolve)?;
        parse(&bytes, query.limit()).map_err(Failure::into_resolve)
    }
}

fn parse(bytes: &[u8], limit: usize) -> Result<Vec<SearchTrack>, Failure> {
    let mut value: Value = serde_json::from_slice(bytes).map_err(|_| Failure::BadResponse)?;
    let rows = value
        .get_mut("collection")
        .and_then(Value::as_array_mut)
        .ok_or(Failure::BadResponse)?;
    rows.iter_mut()
        .take(limit)
        .filter(|row| {
            row.get("policy").and_then(Value::as_str) != Some("BLOCK")
                && row.get("streamable").and_then(Value::as_bool) != Some(false)
        })
        .map(|row| {
            let wire: Wire =
                serde_json::from_value(row.take()).map_err(|_| Failure::BadResponse)?;
            track_result(wire.into_metadata()?)
        })
        .collect()
}

pub(super) fn track_result(metadata: volna_core::Metadata) -> Result<SearchTrack, Failure> {
    if metadata.id.is_empty() || !metadata.id.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(Failure::BadResponse);
    }
    Ok(SearchTrack {
        url: format!("https://api.soundcloud.com/tracks/{}", metadata.id),
        metadata,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::{Reply, serve};

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn search_is_one_metadata_request_with_a_warm_client_id() {
        let (origin, hits) = serve(|_, path, query| {
            assert_eq!(path, "/search/tracks");
            assert!(query.contains("limit=2"));
            Reply::body(200, "application/json", r#"{"collection":[{"kind":"track","id":20,"title":"Музыка"},{"kind":"track","id":21,"title":"Blocked","policy":"BLOCK"}]}"#)
        }).await;
        let provider = SoundCloud::with_origins(origin.clone(), origin);
        *provider.cached_id.lock().unwrap() = Some("0123456789abcdef0123456789abcdef".into());
        let tracks = provider
            .discover(&SearchQuery::new("Музыка", 2).unwrap())
            .await
            .unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].url, "https://api.soundcloud.com/tracks/20");
        assert_eq!(hits.lock().unwrap().len(), 1);
    }

    #[test]
    fn empty_and_malformed_searches_are_distinct() {
        assert!(parse(br#"{"collection":[]}"#, 10).unwrap().is_empty());
        assert!(parse(br#"{}"#, 10).is_err());
        assert!(parse(br#"{"collection":[{"kind":"track","id":20}]}"#, 10).is_err());
    }
}
