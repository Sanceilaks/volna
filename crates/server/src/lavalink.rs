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
    Search(Vec<Track>),
    Playlist(Collection),
    Empty(()),
    Error(LoadError),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Collection {
    info: CollectionInfo,
    plugin_info: serde_json::Map<String, serde_json::Value>,
    tracks: Vec<Track>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CollectionInfo {
    name: String,
    selected_track: i32,
}

fn encode_discovered(tracks: Vec<volna_core::SearchTrack>) -> Result<Vec<Track>, ResolveError> {
    tracks
        .into_iter()
        .map(|track| {
            let info = TrackInfo::from_metadata(track.metadata, track.url);
            let encoded =
                codec::encode(&info).ok_or(ResolveError::Upstream("invalid_track_metadata"))?;
            Ok(Track::new(encoded, info))
        })
        .collect()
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
    let search = [("ytsearch:", "youtube"), ("scsearch:", "soundcloud")]
        .into_iter()
        .find_map(|(prefix, source)| {
            query
                .identifier
                .strip_prefix(prefix)
                .map(|query| (source, query))
        });
    if let Some((source, text)) = search {
        let result = async {
            let query = volna_core::SearchQuery::new(text, 10)?;
            encode_discovered(state.providers.search(source, &query, &headers).await?)
        }
        .await;
        return no_store(
            Json(match result {
                Ok(tracks) if tracks.is_empty() => LoadResult::Empty(()),
                Ok(tracks) => LoadResult::Search(tracks),
                Err(error) => load_failure(error),
            })
            .into_response(),
        );
    }
    match state.providers.album(&query.identifier, &headers).await {
        Ok(Some(album)) => {
            let result = match encode_discovered(album.tracks) {
                Ok(tracks) => LoadResult::Playlist(Collection {
                    info: CollectionInfo {
                        name: album.name,
                        selected_track: -1,
                    },
                    plugin_info: Default::default(),
                    tracks,
                }),
                Err(error) => load_failure(error),
            };
            return no_store(Json(result).into_response());
        }
        Ok(None) => {}
        Err(error) => return no_store(Json(load_failure(error)).into_response()),
    }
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
        ResolveError::UnsupportedPath("invalid_search") => {
            LoadError::result("Invalid search query", "common", "invalid_search")
        }
        ResolveError::InvalidUrl
        | ResolveError::RangeNotSatisfiable(_)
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
