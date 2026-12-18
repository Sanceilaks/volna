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
        .route("/api/v1/search", get(search))
        .route("/api/v1/stream", get(stream::audio))
        .route("/version", get(|| async { env!("CARGO_PKG_VERSION") }))
        .route("/v4/loadtracks", get(lavalink::load_tracks))
        .route("/v4/decodetrack", get(lavalink::decode_track))
        .route(
            "/v4/decodetracks",
            axum::routing::post(lavalink::decode_tracks),
        )
        .route("/v4/websocket", get(not_implemented))
        .route("/", get(ydls::download))
        .route("/{*path}", get(ydls::download))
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchParameters {
    source: String,
    query: String,
    limit: Option<usize>,
}

async fn search(
    State(state): State<Arc<AppState>>,
    parameters: Result<Query<SearchParameters>, axum::extract::rejection::QueryRejection>,
    headers: HeaderMap,
) -> Response {
    let Ok(Query(parameters)) = parameters else {
        return failure(StatusCode::BAD_REQUEST, "invalid_search");
    };
    let query =
        match volna_core::SearchQuery::new(&parameters.query, parameters.limit.unwrap_or(10)) {
            Ok(query) => query,
            Err(error) => return resolve_failure(error),
        };
    crate::stream::no_store(
        match state
            .providers
            .search(&parameters.source, &query, &headers)
            .await
        {
            Ok(tracks) => Json(tracks).into_response(),
            Err(error) => resolve_failure(error),
        },
    )
}

/// Delegates the lookup to the provider registry and renders the HTTP response.
async fn metadata(
    State(state): State<Arc<AppState>>,
    Query(query): Query<MediaQuery>,
    headers: HeaderMap,
) -> Response {
    match state.providers.album(&query.url, &headers).await {
        Ok(Some(album)) => {
            return crate::stream::no_store(
                Json(
                    album
                        .tracks
                        .into_iter()
                        .map(|track| track.metadata)
                        .collect::<Vec<_>>(),
                )
                .into_response(),
            );
        }
        Ok(None) => {}
        Err(error) => return resolve_failure(error),
    }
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
    if let ResolveError::RangeNotSatisfiable(length) = error {
        let mut response = failure(StatusCode::RANGE_NOT_SATISFIABLE, error.code());
        if let Some(length) = length {
            response.headers_mut().insert(
                axum::http::header::CONTENT_RANGE,
                axum::http::HeaderValue::from_str(&format!("bytes */{length}"))
                    .expect("numeric length"),
            );
        }
        return response;
    }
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
        ResolveError::RangeNotSatisfiable(_) => StatusCode::RANGE_NOT_SATISFIABLE,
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

    struct DiscoveryFixture;

    impl volna_core::Provider for DiscoveryFixture {
        fn source(&self) -> &'static str {
            "youtube"
        }
        fn supports(&self, url: &url::Url) -> bool {
            url.host_str() == Some("fixture.example")
        }
        fn metadata<'a>(
            &'a self,
            _: &'a url::Url,
            _: Option<&'a axum::http::HeaderValue>,
        ) -> volna_core::MetadataFuture<'a> {
            Box::pin(async { panic!("discovery must not fetch track metadata or open audio") })
        }
        fn search<'a>(
            &'a self,
            query: &'a volna_core::SearchQuery,
            credential: Option<&'a axum::http::HeaderValue>,
        ) -> volna_core::SearchFuture<'a> {
            assert!(
                credential.is_none(),
                "Yandex token leaked to another provider"
            );
            Box::pin(async move {
                match query.query() {
                    "empty" => Ok(Vec::new()),
                    "error" => Err(volna_core::ResolveError::Upstream("fixture_bad_response")),
                    _ => Ok(["2", "1", "2"].into_iter().map(discovered_track).collect()),
                }
            })
        }
        fn album<'a>(
            &'a self,
            url: &'a url::Url,
            _: Option<&'a axum::http::HeaderValue>,
        ) -> volna_core::AlbumFuture<'a> {
            Box::pin(async move {
                match url.path() {
                    "/album" => Ok(Some(volna_core::Album {
                        name: "Album".into(),
                        tracks: ["2", "1", "2"].into_iter().map(discovered_track).collect(),
                    })),
                    "/empty-album" => Ok(Some(volna_core::Album {
                        name: "Empty".into(),
                        tracks: Vec::new(),
                    })),
                    _ => Ok(None),
                }
            })
        }
        fn open_audio<'a>(
            &'a self,
            _: &'a url::Url,
            _: Option<&'a axum::http::HeaderValue>,
        ) -> volna_core::OpenAudioFuture<'a> {
            Box::pin(async { panic!("metadata-only operation opened audio") })
        }
    }

    fn discovered_track(id: &str) -> volna_core::SearchTrack {
        volna_core::SearchTrack {
            url: format!("https://fixture.example/track/{id}"),
            metadata: fixture_track(id),
        }
    }

    async fn discovery_response(uri: &str) -> (StatusCode, serde_json::Value) {
        let mut providers = Providers::default();
        providers.register(DiscoveryFixture);
        providers.register(volna_spotify::Spotify::new(|_, _, _| {
            Box::pin(async { panic!("search opened Spotify audio") })
        }));
        let response = router(providers, None)
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header("X-Yandex-Music-Token", "secret-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn spotify_credentials_never_reach_another_search_adapter() {
        let mut providers = Providers::default();
        providers.register(DiscoveryFixture);
        let response = router(providers, None)
            .oneshot(
                Request::builder()
                    .uri("/api/v1/search?source=youtube&query=music")
                    .header("X-Spotify-Token", "spotify-secret")
                    .header("X-Yandex-Music-Token", "yandex-secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn native_search_validation_order_urls_and_credential_isolation() {
        let (status, tracks) = discovery_response(
            "/api/v1/search?source=youtube&query=%D0%9C%D1%83%D0%B7%D1%8B%D0%BA%D0%B0",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(tracks.as_array().unwrap().len(), 2);
        assert_eq!(tracks[0]["id"], "2");
        assert_eq!(tracks[1]["id"], "1");
        assert_eq!(tracks[0]["url"], "https://fixture.example/track/2");
        for (parameters, status, code) in [
            (
                "source=youtube&query=",
                StatusCode::BAD_REQUEST,
                "invalid_search",
            ),
            (
                "source=youtube&query=music&limit=0",
                StatusCode::BAD_REQUEST,
                "invalid_search",
            ),
            (
                "source=youtube&query=music&limit=51",
                StatusCode::BAD_REQUEST,
                "invalid_search",
            ),
            (
                "source=youtube&query=music&limit=no",
                StatusCode::BAD_REQUEST,
                "invalid_search",
            ),
            ("query=music", StatusCode::BAD_REQUEST, "invalid_search"),
            (
                "source=unknown&query=music",
                StatusCode::BAD_REQUEST,
                "unsupported_source",
            ),
            (
                "source=spotify&query=music",
                StatusCode::UNAUTHORIZED,
                "spotify_token_required",
            ),
            (
                "source=youtube&query=error",
                StatusCode::BAD_GATEWAY,
                "fixture_bad_response",
            ),
            (
                "source=youtube&query=music&cursor=1",
                StatusCode::BAD_REQUEST,
                "invalid_search",
            ),
        ] {
            let (actual, body) = discovery_response(&format!("/api/v1/search?{parameters}")).await;
            assert_eq!(actual, status, "{parameters}");
            assert_eq!(body["error"], code, "{parameters}");
        }
        assert_eq!(
            discovery_response("/api/v1/search?source=youtube&query=empty")
                .await
                .1,
            serde_json::json!([])
        );
        assert_eq!(
            discovery_response("/api/v1/search?source=youtube&query=music&limit=1")
                .await
                .1
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let oversized = format!("/api/v1/search?source=youtube&query={}", "x".repeat(513));
        assert_eq!(
            discovery_response(&oversized).await.1["error"],
            "invalid_search"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn lavalink_search_and_album_contracts_encode_individual_track_urls() {
        let (_, search) = discovery_response("/v4/loadtracks?identifier=ytsearch%3Amusic").await;
        assert_eq!(search["loadType"], "search");
        assert_eq!(search["data"].as_array().unwrap().len(), 2);
        let encoded = search["data"][0]["encoded"].as_str().unwrap();
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
        serializer.append_pair("encodedTrack", encoded);
        let (_, decoded) =
            discovery_response(&format!("/v4/decodetrack?{}", serializer.finish())).await;
        assert_eq!(decoded["info"]["uri"], "https://fixture.example/track/2");
        assert_eq!(decoded["info"]["identifier"], "2");
        assert_eq!(
            discovery_response("/v4/loadtracks?identifier=ytsearch%3Aempty")
                .await
                .1,
            serde_json::json!({"loadType":"empty","data":null})
        );
        assert_eq!(
            discovery_response("/v4/loadtracks?identifier=ytsearch%3Aerror")
                .await
                .1["data"]["cause"],
            "fixture_bad_response"
        );
        assert_eq!(
            discovery_response("/v4/loadtracks?identifier=ytsearch%3A")
                .await
                .1["loadType"],
            "error"
        );
        let (_, album) =
            discovery_response("/v4/loadtracks?identifier=https://fixture.example/album").await;
        assert_eq!(album["loadType"], "playlist");
        assert_eq!(
            album["data"]["info"],
            serde_json::json!({"name":"Album","selectedTrack":-1})
        );
        let tracks = album["data"]["tracks"].as_array().unwrap();
        assert_eq!(
            tracks
                .iter()
                .map(|track| track["info"]["identifier"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["2", "1", "2"]
        );
        assert_eq!(tracks[2]["info"]["uri"], "https://fixture.example/track/2");
        assert_eq!(
            discovery_response("/v4/loadtracks?identifier=https://fixture.example/empty-album")
                .await
                .1["data"]["tracks"],
            serde_json::json!([])
        );
        let (_, native) =
            discovery_response("/api/v1/metadata?url=https://fixture.example/album").await;
        assert_eq!(
            native,
            serde_json::json!([fixture_track("2"), fixture_track("1"), fixture_track("2")])
        );
    }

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
    async fn yandex_album_requires_a_request_token() {
        let (status, body) =
            error_body("/api/v1/metadata?url=https%3A%2F%2Fmusic.yandex.ru%2Falbum%2F10").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body, r#"{"error":"yandex_token_required"}"#);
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
