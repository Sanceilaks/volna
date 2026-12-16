//! HTTP delivery of provider-owned audio streams.

use std::sync::Arc;

use axum::{
    body::Body,
    extract::{Query, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use volna_core::{AudioFormat, AudioRequest, AudioStream, ByteRange, ResolveError};

use crate::routes::{AppState, MediaQuery, resolve_failure};

pub(crate) async fn audio(
    State(state): State<Arc<AppState>>,
    Query(query): Query<MediaQuery>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    no_store(
        state
            .providers
            .open_audio_request(
                &query.url,
                &headers,
                AudioFormat::Original,
                audio_request(&headers, &method),
            )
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

/// Ignore malformed/multiple ranges and unsupported validators, as HTTP permits.
/// Range applies only to GET, never HEAD.
pub(crate) fn audio_request(headers: &HeaderMap, method: &Method) -> AudioRequest {
    if method != Method::GET || headers.get_all(header::RANGE).iter().count() != 1 {
        return AudioRequest::default();
    }
    let range = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(ByteRange::parse);
    let if_range = match headers.get(header::IF_RANGE) {
        None => None,
        Some(value) => {
            let Ok(value) = value.to_str() else {
                return AudioRequest::default();
            };
            if !value.starts_with('"')
                || !value.ends_with('"')
                || value.len() < 2
                || value.as_bytes()[1..value.len() - 1]
                    .iter()
                    .any(|b| *b != 0x21 && !(0x23..=0x7e).contains(b) && *b < 0x80)
                || headers.get_all(header::IF_RANGE).iter().count() != 1
            {
                return AudioRequest::default();
            }
            Some(value.to_owned())
        }
    };
    AudioRequest { range, if_range }
}

pub(crate) fn audio_response(audio: AudioStream) -> Response {
    let Ok(content_type) = HeaderValue::from_str(audio.content_type().as_ref()) else {
        return resolve_failure(ResolveError::Upstream("invalid_audio_content_type"));
    };
    let content_length = audio.content_length();
    let range = audio.range();
    if range.is_some_and(|range| content_length != Some(range.body_length())) {
        return resolve_failure(ResolveError::Upstream("invalid_audio_range_length"));
    }
    let accepts_ranges = audio.accepts_ranges();
    let etag = audio.etag().cloned();

    // Axum polls the source as the transport accepts bytes and drops it with
    // the response body. Read failures abort the body after headers are sent.
    let mut response = Body::from_stream(audio).into_response();
    response.headers_mut().insert(
        header::ACCEPT_RANGES,
        HeaderValue::from_static(if accepts_ranges { "bytes" } else { "none" }),
    );
    if let Some(range) = range {
        *response.status_mut() = StatusCode::PARTIAL_CONTENT;
        response.headers_mut().insert(
            header::CONTENT_RANGE,
            HeaderValue::from_str(&range.content_range()).expect("numeric content range"),
        );
    }
    if let Some(etag) = etag {
        response.headers_mut().insert(header::ETAG, etag);
    }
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
        fn open_audio_request<'a>(
            &'a self,
            url: &'a Url,
            credential: Option<&'a HeaderValue>,
            format: AudioFormat,
            request: AudioRequest,
        ) -> OpenAudioFuture<'a> {
            if url.path() != "/ranges" {
                return self.open_audio_as(url, credential, format);
            }
            Box::pin(async move {
                if credential.is_none() {
                    return Err(ResolveError::CredentialsRequired("fixture_token_required"));
                }
                let range = request
                    .range
                    .map(|r| {
                        r.resolve(11)
                            .ok_or(ResolveError::RangeNotSatisfiable(Some(11)))
                    })
                    .transpose()?;
                let payload = match range {
                    None => Bytes::from_static(b"firstsecond"),
                    Some(range) => {
                        // The fixture is a random-access source, never a prefix-discarding stream.
                        Bytes::copy_from_slice(
                            &b"firstsecond"[range.start() as usize..=range.end() as usize],
                        )
                    }
                };
                let source = Fixture(Arc::clone(&self.0));
                let mut payload = Some(payload);
                let length = payload.as_ref().unwrap().len() as u64;
                Ok(AudioStream::new(
                    "audio/mpeg".parse().unwrap(),
                    Some(length),
                    stream::poll_fn(move |_| {
                        source.0.polls.fetch_add(1, Ordering::Relaxed);
                        Poll::Ready(payload.take().map(Ok))
                    }),
                )
                .with_range_metadata(
                    range,
                    true,
                    Some(HeaderValue::from_static("\"fixture\"")),
                ))
            })
        }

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
    async fn partial_response_remains_lazy_and_releases_source_on_disconnect() {
        let observations = Arc::new(Observations::default());
        let mut providers = Providers::default();
        providers.register(Fixture(Arc::clone(&observations)));
        let response = router(providers, None)
            .oneshot(
                Request::get("/api/v1/stream?url=https://media.example/ranges")
                    .header("x-fixture-token", "fixture")
                    .header(header::RANGE, "bytes=5-7")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(observations.polls.load(Ordering::Relaxed), 0);
        let prior_drops = observations.drops.load(Ordering::Relaxed);
        drop(response);
        assert_eq!(observations.drops.load(Ordering::Relaxed), prior_drops + 1);
        assert_eq!(observations.polls.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn single_ranges_have_exact_payloads_and_headers_on_native_and_ydls() {
        for uri in [
            "/api/v1/stream?url=https%3A%2F%2Fmedia.example%2Franges",
            "/?url=https%3A%2F%2Fmedia.example%2Franges",
            "/mp3/https://media.example/ranges",
        ] {
            let mut providers = Providers::default();
            providers.register(Fixture(Arc::new(Observations::default())));
            let response = router(providers, None)
                .oneshot(
                    Request::builder()
                        .method("HEAD")
                        .uri(uri)
                        .header("x-fixture-token", "fixture")
                        .header(header::RANGE, "bytes=0-0")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{uri}");
            assert_eq!(response.headers()[header::CONTENT_LENGTH], "11");
            assert!(!response.headers().contains_key(header::CONTENT_RANGE));
            assert!(
                response
                    .into_body()
                    .collect()
                    .await
                    .unwrap()
                    .to_bytes()
                    .is_empty()
            );
            for (range, expected, content_range) in [
                ("bytes=0-0", "f", "bytes 0-0/11"),
                ("bytes=5-7", "sec", "bytes 5-7/11"),
                ("bytes=10-10", "d", "bytes 10-10/11"),
                ("bytes=8-", "ond", "bytes 8-10/11"),
                ("bytes=-3", "ond", "bytes 8-10/11"),
                ("bytes=9-999", "nd", "bytes 9-10/11"),
            ] {
                let mut providers = Providers::default();
                providers.register(Fixture(Arc::new(Observations::default())));
                let response = router(providers, None)
                    .oneshot(
                        Request::get(uri)
                            .header("x-fixture-token", "fixture")
                            .header(header::RANGE, range)
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    response.status(),
                    StatusCode::PARTIAL_CONTENT,
                    "{uri} {range}"
                );
                assert_eq!(response.headers()[header::CONTENT_RANGE], content_range);
                assert_eq!(
                    response.headers()[header::CONTENT_LENGTH],
                    expected.len().to_string()
                );
                assert_eq!(response.headers()[header::ACCEPT_RANGES], "bytes");
                assert_eq!(response.headers()[header::ETAG], "\"fixture\"");
                assert_eq!(
                    response.into_body().collect().await.unwrap().to_bytes(),
                    expected
                );
            }
        }
    }

    #[tokio::test]
    async fn invalid_unsatisfiable_unsupported_and_head_ranges_are_safe() {
        for (path, method, range, validator, status) in [
            (
                "/ranges",
                "GET",
                "bytes=11-",
                None,
                StatusCode::RANGE_NOT_SATISFIABLE,
            ),
            (
                "/ranges",
                "GET",
                "bytes=-0",
                None,
                StatusCode::RANGE_NOT_SATISFIABLE,
            ),
            ("/ranges", "GET", "bytes=5-3", None, StatusCode::OK),
            ("/ranges", "GET", "bytes=0-1,5-6", None, StatusCode::OK),
            ("/ranges", "GET", "garbage", None, StatusCode::OK),
            (
                "/ranges",
                "GET",
                "bytes=0-1",
                Some("W/\"old\""),
                StatusCode::OK,
            ),
            (
                "/ranges",
                "GET",
                "bytes=0-1",
                Some("Wed, 01 Jan 2020 00:00:00 GMT"),
                StatusCode::OK,
            ),
            ("/known", "GET", "bytes=1-", None, StatusCode::OK),
            ("/unknown", "GET", "bytes=-2", None, StatusCode::OK),
            ("/ranges", "HEAD", "bytes=1-", None, StatusCode::OK),
        ] {
            let mut providers = Providers::default();
            providers.register(Fixture(Arc::new(Observations::default())));
            let mut req = Request::builder()
                .method(method)
                .uri(format!("/api/v1/stream?url=https://media.example{path}"))
                .header("x-fixture-token", "fixture")
                .header(header::RANGE, range);
            if let Some(validator) = validator {
                req = req.header(header::IF_RANGE, validator);
            }
            let response = router(providers, None)
                .oneshot(req.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), status, "{path} {method} {range}");
            if status == StatusCode::RANGE_NOT_SATISFIABLE {
                assert_eq!(response.headers()[header::CONTENT_RANGE], "bytes */11");
                let body = response.into_body().collect().await.unwrap().to_bytes();
                assert_eq!(body, r#"{"error":"range_not_satisfiable"}"#);
            } else {
                assert!(!response.headers().contains_key(header::CONTENT_RANGE));
                if method == "HEAD" {
                    assert_eq!(response.headers()[header::CONTENT_LENGTH], "11");
                    assert!(
                        response
                            .into_body()
                            .collect()
                            .await
                            .unwrap()
                            .to_bytes()
                            .is_empty()
                    );
                }
            }
        }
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
    async fn head_opens_but_does_not_poll_an_upstream_stream() {
        let (response, observations) = request("HEAD", "/known", true).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_LENGTH], "11");
        assert_eq!(observations.opens.load(Ordering::Relaxed), 1);
        assert_eq!(observations.polls.load(Ordering::Relaxed), 0);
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
