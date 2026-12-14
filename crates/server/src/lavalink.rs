//! Lavalink v4 track API over Volna's metadata registry.

mod codec;

use std::sync::Arc;

use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use volna_core::{Metadata, ResolveError};

use crate::{
    cache,
    routes::{AppState, failure},
    stream::no_store,
};

#[derive(Deserialize)]
pub(crate) struct LoadQuery {
    identifier: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DecodeQuery {
    encoded_track: String,
}

#[derive(Serialize)]
#[serde(tag = "loadType", content = "data", rename_all = "lowercase")]
enum LoadResult {
    Track(Track),
    Empty(()),
    Error(LoadError),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LoadError {
    message: &'static str,
    severity: &'static str,
    cause: &'static str,
    cause_stack_trace: &'static str,
}

impl LoadError {
    fn result(message: &'static str, severity: &'static str, cause: &'static str) -> LoadResult {
        LoadResult::Error(Self {
            message,
            severity,
            cause,
            cause_stack_trace: "",
        })
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Track {
    encoded: String,
    info: TrackInfo,
    plugin_info: serde_json::Map<String, serde_json::Value>,
    user_data: serde_json::Map<String, serde_json::Value>,
}

impl Track {
    fn new(encoded: String, info: TrackInfo) -> Self {
        Self {
            encoded,
            info,
            plugin_info: Default::default(),
            user_data: Default::default(),
        }
    }
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct TrackInfo {
    identifier: String,
    is_seekable: bool,
    author: String,
    length: u64,
    is_stream: bool,
    position: u64,
    title: String,
    uri: Option<String>,
    artwork_url: Option<String>,
    isrc: Option<String>,
    source_name: String,
}

impl TrackInfo {
    fn from_metadata(metadata: Metadata, uri: String) -> Self {
        Self {
            identifier: metadata.id,
            is_seekable: false,
            author: metadata.artist.unwrap_or_else(|| "Unknown artist".into()),
            length: metadata
                .duration_ms
                .unwrap_or_default()
                .min(i64::MAX as u64),
            is_stream: false,
            position: 0,
            title: metadata.title,
            uri: Some(uri),
            artwork_url: metadata.artwork_url,
            isrc: None,
            source_name: metadata.source.into(),
        }
    }
}

pub(crate) async fn load_tracks(
    State(state): State<Arc<AppState>>,
    Query(query): Query<LoadQuery>,
    headers: HeaderMap,
) -> Response {
    let result = match cache::cached_metadata(
        &state.providers,
        state.metadata_cache.as_ref(),
        &query.identifier,
        &headers,
    )
    .await
    {
        Ok(metadata) => {
            let info = TrackInfo::from_metadata(metadata, query.identifier);
            match codec::encode(&info) {
                Some(encoded) => LoadResult::Track(Track::new(encoded, info)),
                None => LoadError::result(
                    "Track metadata exceeds the wire format limits",
                    "fault",
                    "invalid_track_metadata",
                ),
            }
        }
        Err(error) => load_failure(error),
    };

    no_store(Json(result).into_response())
}

fn load_failure(error: ResolveError) -> LoadResult {
    match error {
        ResolveError::InvalidUrl
        | ResolveError::UnsupportedSource
        | ResolveError::UnsupportedPath(_)
        | ResolveError::NotFound(_) => LoadResult::Empty(()),
        ResolveError::CredentialsRequired(code) => {
            LoadError::result("The source requires a credential", "common", code)
        }
        ResolveError::InvalidCredentials(code) | ResolveError::RejectedCredentials(code) => {
            LoadError::result("The source credential is invalid", "common", code)
        }
        ResolveError::Upstream(code) => {
            LoadError::result("The source lookup failed", "fault", code)
        }
        ResolveError::NotImplemented | ResolveError::AudioFormatUnavailable => LoadError::result(
            "Track loading is not implemented for this source",
            "common",
            "not_implemented",
        ),
    }
}

pub(crate) async fn decode_track(Query(query): Query<DecodeQuery>) -> Response {
    no_store(match decode(query.encoded_track) {
        Some(track) => Json(track).into_response(),
        None => failure(StatusCode::BAD_REQUEST, "invalid_encoded_track"),
    })
}

pub(crate) async fn decode_tracks(Json(encoded): Json<Vec<String>>) -> Response {
    let tracks: Option<Vec<_>> = encoded.into_iter().map(decode).collect();
    no_store(match tracks {
        Some(tracks) => Json(tracks).into_response(),
        None => failure(StatusCode::BAD_REQUEST, "invalid_encoded_track"),
    })
}

fn decode(encoded: String) -> Option<Track> {
    let info = codec::decode(&encoded)?;
    Some(Track::new(encoded, info))
}
