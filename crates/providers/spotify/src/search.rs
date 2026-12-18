//! One bounded Spotify Web API search page using the current request token.

use http::HeaderValue;
use serde::Deserialize;
use volna_core::{ResolveError, SearchQuery, SearchTrack};

use super::{
    Spotify,
    api::{Track, search_track},
};

#[derive(Deserialize)]
struct SearchResponse {
    tracks: SearchPage,
}

#[derive(Deserialize)]
struct SearchPage {
    items: Vec<Track>,
}

impl Spotify {
    pub(super) async fn discover(
        &self,
        query: &SearchQuery,
        credential: Option<&HeaderValue>,
    ) -> Result<Vec<SearchTrack>, ResolveError> {
        let page: SearchResponse = self
            .get(
                "search",
                &[
                    ("q", query.query().to_owned()),
                    ("type", "track".into()),
                    ("limit", query.limit().to_string()),
                    ("offset", "0".into()),
                ],
                credential,
            )
            .await?;
        page.tracks
            .items
            .into_iter()
            .take(query.limit())
            .filter_map(|track| track.into_catalog(&[]).transpose())
            .map(|track| track.map(|track| search_track(track.metadata)))
            .collect()
    }
}
