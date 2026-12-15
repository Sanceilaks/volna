//! HTTP routing and translation between provider results and API responses.

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    middleware,
    response::{IntoResponse, Response},
    routing::get,
};
use serde::{Deserialize, Serialize};
use volna_core::{Providers, ResolveError};

use crate::{cache, cache::MetadataCache, lavalink, stream, ydls};

pub(crate) struct AppState {
    pub(crate) providers: Providers,
    pub(crate) metadata_cache: Option<MetadataCache>,
}

/// Registers the native and compatible HTTP APIs.
///
/// The health probe reports that the HTTP process can answer requests. It
/// performs no upstream network calls.
pub(crate) fn router(providers: Providers, metadata_cache: Option<MetadataCache>) -> Router {
    let state = Arc::new(AppState {
        providers,
        metadata_cache,
    });
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/api/v1/metadata", get(metadata))
        .route("/api/v1/stream", get(stream::audio).head(stream::head))
        .route("/version", get(|| async { env!("CARGO_PKG_VERSION") }))
        .route("/v4/loadtracks", get(lavalink::load_tracks))
        .route("/v4/decodetrack", get(lavalink::decode_track))
        .route(
            "/v4/decodetracks",
            axum::routing::post(lavalink::decode_tracks),
        )
        .route("/v4/websocket", get(not_implemented))
        .route("/", get(ydls::download).head(stream::head))
        .route("/{*path}", get(ydls::download).head(stream::head))
        .with_state(state)
        .layer(middleware::from_fn(crate::http_log::log_request))
}

async fn not_implemented() -> Response {
    failure(StatusCode::NOT_IMPLEMENTED, "not_implemented")
}

#[derive(Deserialize)]
pub(crate) struct MediaQuery {
    pub(crate) url: String,
}

/// Delegates the lookup to the provider registry and renders the HTTP response.
async fn metadata(
    State(state): State<Arc<AppState>>,
    Query(query): Query<MediaQuery>,
    headers: HeaderMap,
) -> Response {
    // Playlists are resolved independently of the single-track cache: a watch
    // URL can name both a video and a playlist.
    match state.providers.playlist(&query.url, &headers).await {
        Ok(Some(tracks)) => return Json(tracks).into_response(),
        Ok(None) => {}
        Err(error) => return resolve_failure(error),
    }
    match cache::cached_metadata(
        &state.providers,
        state.metadata_cache.as_ref(),
        &query.url,
        &headers,
    )
    .await
    {
        Ok(metadata) => Json(metadata).into_response(),
        Err(error) => resolve_failure(error),
    }
}

pub(crate) fn resolve_failure(error: ResolveError) -> Response {
    let status = match &error {
        ResolveError::InvalidUrl
        | ResolveError::UnsupportedSource
        | ResolveError::InvalidCredentials(_)
        | ResolveError::UnsupportedPath(_) => StatusCode::BAD_REQUEST,
        ResolveError::CredentialsRequired(_) | ResolveError::RejectedCredentials(_) => {
            StatusCode::UNAUTHORIZED
        }
        ResolveError::NotFound(_) => StatusCode::NOT_FOUND,
        ResolveError::Upstream(_) => StatusCode::BAD_GATEWAY,
        ResolveError::NotImplemented | ResolveError::AudioFormatUnavailable => {
            StatusCode::NOT_IMPLEMENTED
        }
    };

    if status.is_server_error() {
        log::warn!(
            "volna.resolve.failed error={} status={}",
            error.code(),
            status.as_u16()
        );
    } else {
        log::debug!(
            "volna.resolve.failed error={} status={}",
            error.code(),
            status.as_u16()
        );
    }

    failure(status, error.code())
}

#[derive(Serialize)]
struct ErrorBody {
    /// Machine-readable error code for responses constructed by this service.
    error: &'static str,
}

pub(crate) fn failure(status: StatusCode, error: &'static str) -> Response {
    (status, Json(ErrorBody { error })).into_response()
}

#[cfg(test)]
mod tests {
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use http_body_util::BodyExt;
    use tower::ServiceExt;
    use volna_core::Providers;
    use volna_yandex_music::YandexMusic;

    use super::router;

    struct PlaylistFixture;

    impl volna_core::Provider for PlaylistFixture {
        fn supports(&self, url: &url::Url) -> bool {
            url.host_str() == Some("fixture.example")
        }

        fn metadata<'a>(
            &'a self,
            _: &'a url::Url,
            _: Option<&'a axum::http::HeaderValue>,
        ) -> volna_core::MetadataFuture<'a> {
            Box::pin(async { Ok(fixture_track("single")) })
        }

        fn playlist<'a>(
            &'a self,
            url: &'a url::Url,
            _: Option<&'a axum::http::HeaderValue>,
        ) -> volna_core::PlaylistFuture<'a> {
            Box::pin(async move {
                match url.path() {
                    "/playlist" => Ok(Some(vec![
                        fixture_track("2"),
                        fixture_track("1"),
                        fixture_track("2"),
                    ])),
                    "/empty" => Ok(Some(Vec::new())),
                    "/missing" => Err(volna_core::ResolveError::NotFound("fixture_not_found")),
                    _ => Ok(None),
                }
            })
        }
    }

    fn fixture_track(id: &str) -> volna_core::Metadata {
        volna_core::Metadata {
            id: id.into(),
            source: "fixture",
            title: "Song".into(),
            artist: None,
            duration_ms: None,
            artwork_url: None,
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn native_metadata_distinguishes_playlists_empty_lists_tracks_and_errors() {
        for (path, status, expected) in [
            (
                "playlist",
                StatusCode::OK,
                serde_json::json!([fixture_track("2"), fixture_track("1"), fixture_track("2")]),
            ),
            ("empty", StatusCode::OK, serde_json::json!([])),
            (
                "track",
                StatusCode::OK,
                serde_json::json!(fixture_track("single")),
            ),
            (
                "missing",
                StatusCode::NOT_FOUND,
                serde_json::json!({"error":"fixture_not_found"}),
            ),
        ] {
            let mut providers = Providers::default();
            providers.register(PlaylistFixture);
            let response = router(providers, None)
                .oneshot(
                    Request::builder()
                        .uri(format!(
                            "/api/v1/metadata?url=https://fixture.example/{path}"
                        ))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), status, "{path}");
            let body = response.into_body().collect().await.unwrap().to_bytes();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
                expected,
                "{path}"
            );
        }
    }

    async fn error_body(uri: &str) -> (StatusCode, String) {
        let mut providers = Providers::default();
        providers.register(YandexMusic::new());
        let response = router(providers, None)
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        let status = response.status();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        (
            status,
            String::from_utf8(bytes.to_vec()).expect("utf-8 body"),
        )
    }

    #[tokio::test]
    async fn yandex_album_path_is_a_bad_request() {
        let (status, body) =
            error_body("/api/v1/metadata?url=https%3A%2F%2Fmusic.yandex.ru%2Falbum%2F10").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body, r#"{"error":"yandex_unsupported_path"}"#);
    }

    #[tokio::test]
    async fn yandex_track_without_a_token_is_unauthorized() {
        let (status, body) = error_body(
            "/api/v1/metadata?url=https%3A%2F%2Fmusic.yandex.ru%2Falbum%2F10%2Ftrack%2F20",
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body, r#"{"error":"yandex_token_required"}"#);
    }
}
