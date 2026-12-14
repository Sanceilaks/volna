//! HTTP delivery of provider-owned audio streams.

use std::sync::Arc;

use axum::{
    body::Body,
    extract::{Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use volna_core::{AudioStream, ResolveError};

use crate::routes::{AppState, MediaQuery, resolve_failure};

pub(crate) async fn audio(
    State(state): State<Arc<AppState>>,
    Query(query): Query<MediaQuery>,
    headers: HeaderMap,
) -> Response {
    no_store(
        state
            .providers
            .open_audio(&query.url, &headers)
            .await
            .map_or_else(resolve_failure, audio_response),
    )
}

/// Prevent shared caches from storing responses that depend on a request token.
pub(crate) fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// Avoid opening an upstream stream just to discard its body.
pub(crate) async fn head() -> impl IntoResponse {
    (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET")])
}

pub(crate) fn audio_response(audio: AudioStream) -> Response {
    let Ok(content_type) = HeaderValue::from_str(audio.content_type().as_ref()) else {
        return resolve_failure(ResolveError::Upstream("invalid_audio_content_type"));
    };
    let content_length = audio.content_length();

    // Axum polls the source as the transport accepts bytes and drops it with
    // the response body. Read failures abort the body after headers are sent.
    let mut response = Body::from_stream(audio).into_response();
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, content_type);
    if let Some(length) = content_length {
        response
            .headers_mut()
            .insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    }

    response
}

#[cfg(test)]
mod tests {
    use std::{
        io,
        sync::atomic::{AtomicUsize, Ordering},
        task::Poll,
    };

    use axum::{body::Bytes, http::Request};
    use futures_util::stream;
    use http_body_util::BodyExt;
    use tower::ServiceExt;
    use url::Url;
    use volna_core::{AudioFormat, Metadata, MetadataFuture, OpenAudioFuture, Provider, Providers};

    use super::*;
    use crate::routes::router;

    #[derive(Default)]
    struct Observations {
        opens: AtomicUsize,
        polls: AtomicUsize,
        drops: AtomicUsize,
    }

    struct Fixture(Arc<Observations>);

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.0.drops.fetch_add(1, Ordering::Relaxed);
        }
    }

    impl Provider for Fixture {
        fn supports(&self, url: &Url) -> bool {
            url.host_str() == Some("media.example")
        }

        fn credential_header(&self) -> Option<&'static str> {
            Some("x-fixture-token")
        }

        fn metadata<'a>(&'a self, url: &'a Url, _: Option<&'a HeaderValue>) -> MetadataFuture<'a> {
            Box::pin(async move {
                Ok(Metadata {
                    id: url.path().trim_start_matches('/').into(),
                    source: "fixture",
                    title: "Test audio 🎵".into(),
                    artist: Some("Test artist".into()),
                    duration_ms: Some(1_000),
                    artwork_url: None,
                })
            })
        }

        fn open_audio<'a>(
            &'a self,
            url: &'a Url,
            credential: Option<&'a HeaderValue>,
        ) -> OpenAudioFuture<'a> {
            self.fixture_audio(url, credential, "audio/mpeg")
        }

        fn open_audio_as<'a>(
            &'a self,
            url: &'a Url,
            credential: Option<&'a HeaderValue>,
            format: AudioFormat,
        ) -> OpenAudioFuture<'a> {
            Box::pin(async move {
                let content_type = if url.path() == "/both" && format == AudioFormat::M4a {
                    "audio/mp4"
                } else {
                    "audio/mpeg"
                };
                let audio = self.fixture_audio(url, credential, content_type).await?;
                if !format.accepts(audio.content_type()) {
                    return Err(ResolveError::AudioFormatUnavailable);
                }
                Ok(audio)
            })
        }
    }

    impl Fixture {
        fn fixture_audio<'a>(
            &'a self,
            url: &'a Url,
            credential: Option<&'a HeaderValue>,
            content_type: &'static str,
        ) -> OpenAudioFuture<'a> {
            self.0.opens.fetch_add(1, Ordering::Relaxed);
            Box::pin(async move {
                if credential.is_none() {
                    return Err(ResolveError::CredentialsRequired("fixture_token_required"));
                }
                let fail = url.path() == "/broken";
                let known_length = matches!(url.path(), "/known" | "/both");
                let mut chunks = [
                    Ok(Bytes::from_static(b"first")),
                    if fail {
                        Err(io::Error::other("fixture read error"))
                    } else {
                        Ok(Bytes::from_static(b"second"))
                    },
                ]
                .into_iter();
                let source = Fixture(Arc::clone(&self.0));
                Ok(AudioStream::new(
                    content_type.parse().expect("MIME"),
                    known_length.then_some(11),
                    stream::poll_fn(move |_| {
                        source.0.polls.fetch_add(1, Ordering::Relaxed);
                        Poll::Ready(chunks.next())
                    }),
                ))
            })
        }
    }

    async fn request(method: &str, path: &str, token: bool) -> (Response, Arc<Observations>) {
        request_uri(
            method,
            &format!("/api/v1/stream?url=https%3A%2F%2Fmedia.example{path}"),
            token,
        )
        .await
    }

    async fn request_uri(method: &str, uri: &str, token: bool) -> (Response, Arc<Observations>) {
        let observations = Arc::new(Observations::default());
        let mut providers = Providers::default();
        providers.register(Fixture(Arc::clone(&observations)));

        let mut request = Request::builder().method(method).uri(uri);
        if token {
            request = request.header("x-fixture-token", "fixture");
        }

        let response = router(providers, None)
            .oneshot(request.body(Body::empty()).expect("request"))
            .await
            .expect("response");

        (response, observations)
    }

    #[tokio::test]
    async fn body_pulls_audio_one_chunk_at_a_time_and_releases_the_source_on_drop() {
        let (response, observations) = request("GET", "/known", true).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "audio/mpeg");
        assert_eq!(response.headers()[header::CONTENT_LENGTH], "11");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(observations.polls.load(Ordering::Relaxed), 0);

        let mut body = response.into_body();
        let frame = body
            .frame()
            .await
            .expect("first frame")
            .expect("data frame");
        assert_eq!(&frame.into_data().expect("audio bytes")[..], b"first");
        assert_eq!(observations.polls.load(Ordering::Relaxed), 1);

        // The router drops its provider state when the request finishes. Only
        // the reader owned by the response body remains after that point.
        let prior_drops = observations.drops.load(Ordering::Relaxed);
        drop(body);
        assert_eq!(observations.drops.load(Ordering::Relaxed), prior_drops + 1);
    }

    #[tokio::test]
    async fn successful_body_yields_all_audio_bytes_in_order() {
        let (response, _) = request("GET", "/known", true).await;
        let body = response
            .into_body()
            .collect()
            .await
            .expect("audio")
            .to_bytes();
        assert_eq!(&body[..], b"firstsecond");
    }

    #[tokio::test]
    async fn read_failure_stays_a_body_error_after_audio_has_started() {
        let (response, _) = request("GET", "/broken", true).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!response.headers().contains_key(header::CONTENT_LENGTH));

        let mut body = response.into_body();
        assert!(body.frame().await.expect("audio frame").is_ok());
        assert!(body.frame().await.expect("read failure").is_err());
    }

    #[tokio::test]
    async fn opening_failure_returns_the_provider_error_as_json() {
        let (response, observations) = request("GET", "/known", false).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let body = response
            .into_body()
            .collect()
            .await
            .expect("JSON")
            .to_bytes();
        assert_eq!(&body[..], br#"{"error":"fixture_token_required"}"#);
        assert_eq!(observations.polls.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn head_does_not_open_an_upstream_stream() {
        let (response, observations) = request("HEAD", "/known", true).await;
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(observations.opens.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn ydls_query_and_path_forms_stream_the_same_audio() {
        for uri in [
            "/?url=https%3A%2F%2Fmedia.example%2Fknown",
            "/https://media.example/known",
            "/?format=mp3&url=https%3A%2F%2Fmedia.example%2Fknown",
            "/mp3/https://media.example/known",
            "/media.example/known",
        ] {
            let (response, observations) = request_uri("GET", uri, true).await;
            assert_eq!(response.status(), StatusCode::OK, "{uri}");
            assert_eq!(response.headers()[header::CONTENT_LENGTH], "11");
            assert_eq!(observations.polls.load(Ordering::Relaxed), 0);
            assert!(
                response.headers()[header::CONTENT_DISPOSITION]
                    .to_str()
                    .unwrap()
                    .starts_with("attachment")
            );
            let body = response
                .into_body()
                .collect()
                .await
                .expect("audio")
                .to_bytes();
            assert_eq!(&body[..], b"firstsecond");
        }
    }

    #[tokio::test]
    async fn ydls_selects_m4a_before_opening_audio_in_both_url_forms() {
        for uri in [
            "/?format=m4a&url=https%3A%2F%2Fmedia.example%2Fboth",
            "/m4a/https://media.example/both",
        ] {
            let (response, observations) = request_uri("GET", uri, true).await;
            assert_eq!(response.status(), StatusCode::OK, "{uri}");
            assert_eq!(response.headers()[header::CONTENT_TYPE], "audio/mp4");
            assert_eq!(
                response.headers()[header::CONTENT_DISPOSITION],
                "attachment; filename=\"audio.m4a\""
            );
            assert_eq!(response.headers()[header::CONTENT_LENGTH], "11");
            assert_eq!(observations.opens.load(Ordering::Relaxed), 1);
            assert_eq!(observations.polls.load(Ordering::Relaxed), 0);
            let audio = response
                .into_body()
                .collect()
                .await
                .expect("audio")
                .to_bytes();
            assert_eq!(&audio[..], b"firstsecond");
        }
        let (response, _) = request("GET", "/both", true).await;
        assert_eq!(response.headers()[header::CONTENT_TYPE], "audio/mpeg");
    }

    #[tokio::test]
    async fn ydls_never_labels_mp3_as_flac_or_silently_ignores_options() {
        let (response, _) = request_uri("GET", "/flac/https://media.example/known", true).await;
        assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);

        for uri in [
            "/mp3+retranscode/https://media.example/known",
            "/?url=https%3A%2F%2Fmedia.example%2Fknown&time=30s",
        ] {
            let (response, observations) = request_uri("GET", uri, true).await;
            assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
            assert_eq!(observations.opens.load(Ordering::Relaxed), 0);
        }
    }

    #[tokio::test]
    async fn lavalink_loads_metadata_and_decodes_the_track_without_opening_audio() {
        let (response, observations) = request_uri(
            "GET",
            "/v4/loadtracks?identifier=https%3A%2F%2Fmedia.example%2Fknown",
            true,
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(observations.opens.load(Ordering::Relaxed), 0);
        let body = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        let loaded: serde_json::Value = serde_json::from_slice(&body).expect("load result");
        assert_eq!(loaded["loadType"], "track");
        assert_eq!(loaded["data"]["info"]["title"], "Test audio 🎵");
        let encoded = loaded["data"]["encoded"].as_str().expect("encoded track");
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("encodedTrack", encoded)
            .finish();
        let (decoded, _) = request_uri("GET", &format!("/v4/decodetrack?{query}"), false).await;
        assert_eq!(decoded.status(), StatusCode::OK);
        let body = decoded
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
            loaded["data"]
        );

        let decoded = router(Providers::default(), None)
            .oneshot(
                Request::post("/v4/decodetracks")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!([encoded, encoded]).to_string(),
                    ))
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(decoded.status(), StatusCode::OK);
        let body = decoded
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
            serde_json::json!([loaded["data"], loaded["data"]])
        );
    }
}
