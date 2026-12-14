//! HTTP routing and translation between provider results and API responses.

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::{Deserialize, Serialize};
use volna_core::{Providers, ResolveError};

/// Registers the native API and the reserved Lavalink and ydls entry points.
///
/// The health probe reports that the HTTP process can answer requests. It
/// performs no upstream network calls.
pub fn router(providers: Providers) -> Router {
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/api/v1/metadata", get(metadata))
        .route("/version", get(|| async { env!("CARGO_PKG_VERSION") }))
        .route("/v4/loadtracks", get(not_implemented))
        .route("/v4/websocket", get(not_implemented))
        .route("/", get(not_implemented))
        .route("/{*path}", get(ydls_path))
        .with_state(Arc::new(providers))
}

/// Recognizes the two ydls path shapes before format and option parsing exists.
async fn ydls_path(uri: axum::http::Uri) -> Response {
    // ydls embeds a raw URL after an optional format segment. Keep the path
    // intact so its scheme separator survives detection.
    let path = uri.path().trim_start_matches('/');
    let is_url = |value: &str| value.starts_with("https://") || value.starts_with("http://");

    if is_url(path) || path.split_once('/').is_some_and(|(_, url)| is_url(url)) {
        return not_implemented().await;
    }

    failure(StatusCode::NOT_FOUND, "not_found")
}

async fn not_implemented() -> Response {
    failure(StatusCode::NOT_IMPLEMENTED, "not_implemented")
}

#[derive(Deserialize)]
struct MetadataQuery {
    url: String,
}

/// Delegates the lookup to the provider registry and renders the HTTP response.
async fn metadata(
    State(providers): State<Arc<Providers>>,
    Query(query): Query<MetadataQuery>,
    headers: HeaderMap,
) -> Response {
    match providers.metadata(&query.url, &headers).await {
        Ok(metadata) => Json(metadata).into_response(),
        Err(ResolveError::InvalidUrl) => failure(StatusCode::BAD_REQUEST, "invalid_url"),
        Err(ResolveError::UnsupportedSource) => {
            failure(StatusCode::BAD_REQUEST, "unsupported_source")
        }
        Err(ResolveError::CredentialsRequired(code)) => failure(StatusCode::UNAUTHORIZED, code),
        Err(ResolveError::InvalidCredentials(code)) => failure(StatusCode::BAD_REQUEST, code),
        Err(ResolveError::NotImplemented) => not_implemented().await,
    }
}

#[derive(Serialize)]
struct ErrorBody {
    /// Machine-readable error code for responses constructed by this service.
    error: &'static str,
}

fn failure(status: StatusCode, error: &'static str) -> Response {
    (status, Json(ErrorBody { error })).into_response()
}
