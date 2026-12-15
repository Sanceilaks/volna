//! Catalog requests for one track.
//!
//! The token is attached only to this client, and only while the request URL is still
//! the configured API origin. A redirect that leaves that origin is refused, so the
//! token is not sent to the storage host that serves the audio file.

use std::time::Duration;

use http::{
    HeaderName, HeaderValue,
    header::{ACCEPT, ACCEPT_LANGUAGE, AUTHORIZATION, CONTENT_TYPE},
};
use reqwest::redirect::Policy;
use url::Url;

use crate::YandexMusic;
use crate::error::Failure;
use crate::link::TrackLink;
use crate::track::track_from_payload;

/// Android client name the catalog expects. It is a public client identity, not a secret.
const UPSTREAM_CLIENT: HeaderValue = HeaderValue::from_static("YandexMusicAndroid/24023621");

const CLIENT_HEADER: HeaderName = HeaderName::from_static("x-yandex-music-client");
pub(super) const UPSTREAM_USER_AGENT: &str = "Yandex-Music-API";
pub(super) const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const MAX_BODY: usize = 1024 * 1024;

pub(super) fn build_client(base: &Url) -> reqwest::Result<reqwest::Client> {
    let allowed = base.clone();
    reqwest::Client::builder()
        .user_agent(UPSTREAM_USER_AGENT)
        .timeout(REQUEST_TIMEOUT)
        .connect_timeout(REQUEST_TIMEOUT)
        .referer(false)
        .redirect(Policy::custom(move |attempt| {
            // Stay on the origin that was allowed to see the token. Two hops are enough
            // for a catalog that rarely redirects; the next hop is refused.
            if same_origin(&allowed, attempt.url()) && attempt.previous().len() < 3 {
                attempt.follow()
            } else {
                attempt.error("unexpected redirect")
            }
        }))
        .build()
}

/// Adds the headers every catalog call sends, including the token for this request.
///
/// The caller builds the request on the catalog client. Media downloads do not
/// use this function, so the token stays on the catalog origin.
pub(super) fn with_catalog_headers(
    builder: reqwest::RequestBuilder,
    authorization: HeaderValue,
) -> reqwest::RequestBuilder {
    builder
        .header(AUTHORIZATION, authorization)
        .header(CLIENT_HEADER, UPSTREAM_CLIENT)
        .header(ACCEPT, HeaderValue::from_static("application/json"))
        .header(ACCEPT_LANGUAGE, HeaderValue::from_static("ru"))
}

impl YandexMusic {
    pub(super) async fn fetch_track(
        &self,
        authorization: HeaderValue,
        link: &TrackLink<'_>,
    ) -> Result<volna_core::Metadata, Failure> {
        let url = tracks_url(&self.base)?;
        let response = with_catalog_headers(self.catalog.post(url), authorization)
            .header(
                CONTENT_TYPE,
                HeaderValue::from_static("application/x-www-form-urlencoded"),
            )
            .body(link.form_body())
            .send()
            .await
            .map_err(transport_failure)?;

        let status = response.status();
        let track_id = link.track_id();
        if !status.is_success() {
            if matches!(status.as_u16(), 401 | 403 | 404) {
                log::debug!(
                    "yandex.music.track.finished id={track_id} status={}",
                    status.as_u16()
                );
            } else {
                log::warn!(
                    "yandex.music.track.failed reason=status id={track_id} status={}",
                    status.as_u16()
                );
            }
            let _ = read_limited(response, MAX_BODY, transport_failure).await;
            return Err(status_failure(status));
        }
        log::debug!(
            "yandex.music.track.finished id={track_id} status={}",
            status.as_u16()
        );

        let body = read_limited(response, MAX_BODY, transport_failure).await?;
        track_from_payload(&body)
    }
}

fn tracks_url(base: &Url) -> Result<Url, Failure> {
    let mut url = base.clone();
    url.set_path("/tracks");
    url.set_query(None);
    url.set_fragment(None);
    if same_origin(base, &url) {
        Ok(url)
    } else {
        Err(Failure::Unavailable)
    }
}

/// Same scheme, host, and port. A downgrade to plain HTTP or a different port does not match.
pub(super) fn same_origin(base: &Url, url: &Url) -> bool {
    url.scheme() == base.scheme()
        && url.host() == base.host()
        && url.port_or_known_default() == base.port_or_known_default()
}

pub(super) fn status_failure(status: reqwest::StatusCode) -> Failure {
    match status.as_u16() {
        401 | 403 => Failure::Unauthorized,
        404 => Failure::NotFound,
        400..=499 => Failure::BadResponse,
        _ => Failure::Unavailable,
    }
}

pub(super) fn transport_failure(err: reqwest::Error) -> Failure {
    if err.is_redirect() {
        log::warn!("yandex.music.track.failed reason=redirect");
    } else if err.is_timeout() {
        log::warn!("yandex.music.track.failed reason=timeout");
    } else {
        log::warn!("yandex.music.track.failed reason=transport error={err}");
    }
    Failure::Unavailable
}

/// Transport failure for a request whose URL is a signed file address.
///
/// The error text from the HTTP client includes that URL, so it is not logged.
pub(super) fn redacted_transport_failure(err: reqwest::Error) -> Failure {
    if err.is_redirect() {
        log::warn!("yandex.music.audio.failed reason=redirect");
    } else if err.is_timeout() {
        log::warn!("yandex.music.audio.failed reason=timeout");
    } else {
        log::warn!("yandex.music.audio.failed reason=transport");
    }
    Failure::Unavailable
}

/// Reads the body until it ends or it crosses `max`.
///
/// Stopping at the limit drops the rest of the response with the connection.
/// A track listing and a download description are both far smaller than their limits.
pub(super) async fn read_limited(
    mut response: reqwest::Response,
    max: usize,
    fail: impl Fn(reqwest::Error) -> Failure,
) -> Result<Vec<u8>, Failure> {
    let limit = u64::try_from(max).unwrap_or(u64::MAX);
    if response
        .content_length()
        .is_some_and(|length| length > limit)
    {
        log::warn!("yandex.music.response.failed reason=body_too_large");
        return Err(Failure::BadResponse);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(&fail)? {
        let next = body.len().saturating_add(chunk.len());
        if next > max {
            log::warn!("yandex.music.response.failed reason=body_too_large");
            return Err(Failure::BadResponse);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use http::HeaderValue;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
        time::timeout,
    };
    use url::Url;
    use volna_core::{Provider, ResolveError};

    use super::same_origin;
    use crate::YandexMusic;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn discovery_metadata_uses_one_request_and_keeps_tokens_out_of_urls() {
        for album in [false, true] {
            let body = if album {
                r#"{"result":{"title":"Album","trackCount":2,"volumes":[[{"id":20,"title":"First"},{"id":21,"title":"Second"}]]}}"#
            } else {
                r#"{"result":{"tracks":{"results":[{"id":20,"title":"First"},{"id":21,"title":"Second"}]}}}"#
            };
            let (base, recorded) = serve(200, "", body).await;
            let provider = YandexMusic::with_base(base);
            let header = HeaderValue::from_static("secret-token");
            let started = std::time::Instant::now();
            if album {
                let url = Url::parse("https://music.yandex.ru/album/42").unwrap();
                let result = provider.album(&url, Some(&header)).await.unwrap().unwrap();
                assert_eq!(result.tracks.len(), 2);
                assert_eq!(result.tracks[0].url, "https://music.yandex.ru/track/20");
            } else {
                let query = volna_core::SearchQuery::new("Музыка", 2).unwrap();
                assert_eq!(
                    provider.search(&query, Some(&header)).await.unwrap().len(),
                    2
                );
            }
            println!(
                "local fixture album={album} elapsed_us={} catalog_requests=1 media_requests=0",
                started.elapsed().as_micros()
            );
            let raw = recorded.await.unwrap();
            let (request_line, rest) = raw.split_once("\r\n").unwrap();
            assert!(!request_line.contains("secret-token"));
            assert_eq!(
                header_value(rest, "authorization"),
                Some("OAuth secret-token")
            );
            if album {
                assert_eq!(request_line, "GET /albums/42/with-tracks HTTP/1.1");
            } else {
                assert!(request_line.starts_with("GET /search?"));
                assert!(request_line.contains("page=0"));
                assert!(request_line.contains("page-size=2"));
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn search_redirect_cannot_forward_the_request_token() {
        let trap = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let location = format!("location: http://{}/steal\r\n", trap.local_addr().unwrap());
        let (base, recorded) = serve(302, &location, "").await;
        let provider = YandexMusic::with_base(base);
        let query = volna_core::SearchQuery::new("music", 10).unwrap();
        assert_eq!(
            provider
                .search(&query, Some(&HeaderValue::from_static("secret-token")))
                .await
                .unwrap_err()
                .code(),
            "yandex_unavailable"
        );
        assert!(
            timeout(Duration::from_millis(100), trap.accept())
                .await
                .is_err()
        );
        recorded.await.unwrap();
    }

    #[test]
    fn credential_origin_stays_on_the_api_host() {
        let base = Url::parse("https://api.music.yandex.net").expect("api origin");
        let tracks = Url::parse("https://api.music.yandex.net/tracks").expect("tracks");
        assert!(same_origin(&base, &tracks));
        assert!(!same_origin(
            &base,
            &Url::parse("https://evil.example/tracks").expect("other host")
        ));
        assert!(!same_origin(
            &base,
            &Url::parse("http://api.music.yandex.net/tracks").expect("downgrade")
        ));
        assert!(!same_origin(
            &base,
            &Url::parse("https://api.music.yandex.net:444/tracks").expect("other port")
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn playlist_lookup_sends_the_token_only_in_authorization() {
        let (base, recorded) = serve(
            200,
            "",
            r#"{"result":{"trackCount":1,"tracks":[{"track":{"id":"20","title":"Night Tide"}}]}}"#,
        )
        .await;
        let provider = YandexMusic::with_base(base);
        let url = Url::parse("https://music.yandex.ru/users/listener/playlists/42").unwrap();
        let header = HeaderValue::from_static("secret-token");
        let tracks = provider
            .playlist(&url, Some(&header))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(tracks[0].id, "20");
        let raw = recorded.await.unwrap();
        let (request_line, rest) = raw.split_once("\r\n").unwrap();
        assert_eq!(request_line, "GET /users/listener/playlists/42 HTTP/1.1");
        assert!(!request_line.contains("secret-token"));
        assert_eq!(
            header_value(rest, "authorization"),
            Some("OAuth secret-token")
        );
    }

    #[tokio::test]
    async fn playlist_redirect_cannot_forward_the_token_to_another_origin() {
        let trap = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let location = format!("location: http://{}/steal\r\n", trap.local_addr().unwrap());
        let (base, recorded) = serve(302, &location, "").await;
        let provider = YandexMusic::with_base(base);
        let url = Url::parse("https://music.yandex.ru/users/listener/playlists/42").unwrap();
        let header = HeaderValue::from_static("secret-token");
        assert!(matches!(
            provider.playlist(&url, Some(&header)).await,
            Err(ResolveError::Upstream("yandex_unavailable"))
        ));
        assert!(
            timeout(Duration::from_millis(100), trap.accept())
                .await
                .is_err()
        );
        recorded.await.unwrap();
    }

    #[tokio::test]
    async fn loads_one_track_and_keeps_the_token_out_of_the_url() {
        let (base, recorded) = serve(
            200,
            "",
            r#"{"result":[{"id":"20","title":"Night Tide","artists":[{"name":"Harbor"}],"durationMs":185000,"coverUri":"avatars.yandex.net/get-music-content/cover/%%"}]}"#,
        )
        .await;
        let provider = YandexMusic::with_base(base);
        let url = Url::parse("https://music.yandex.ru/album/10/track/20").expect("link");
        let header = HeaderValue::from_static("  secret-token  ");
        let metadata = provider
            .metadata(&url, Some(&header))
            .await
            .expect("metadata");

        assert_eq!(metadata.id, "20");
        assert_eq!(metadata.source, "yandex-music");
        assert_eq!(metadata.title, "Night Tide");
        assert_eq!(metadata.artist.as_deref(), Some("Harbor"));
        assert_eq!(metadata.duration_ms, Some(185_000));
        assert_eq!(
            metadata.artwork_url.as_deref(),
            Some("https://avatars.yandex.net/get-music-content/cover/400x400")
        );

        let raw = recorded.await.expect("request task");
        let (request_line, rest) = raw.split_once("\r\n").expect("request line");
        assert_eq!(request_line, "POST /tracks HTTP/1.1");
        assert!(!request_line.contains("secret-token"));
        let (headers, body) = rest.split_once("\r\n\r\n").expect("body");
        assert_eq!(
            header_value(headers, "authorization"),
            Some("OAuth secret-token")
        );
        assert!(body.contains("track-ids=20%3A10"));
        assert!(body.contains("with-positions=True"));
        for line in headers.lines() {
            if line
                .split_once(':')
                .is_some_and(|(name, _)| name.eq_ignore_ascii_case("authorization"))
            {
                continue;
            }
            assert!(!line.contains("secret-token"), "{line}");
        }
        assert!(!body.contains("secret-token"));
    }

    #[tokio::test]
    async fn reports_a_rejected_token() {
        let err = fetch(401, r#"{"error":"unauthorized"}"#).await;
        assert!(matches!(
            err,
            ResolveError::RejectedCredentials("invalid_yandex_token")
        ));
    }

    #[tokio::test]
    async fn reports_an_empty_listing_as_missing() {
        let err = fetch(200, r#"{"result":[]}"#).await;
        assert!(matches!(err, ResolveError::NotFound("yandex_not_found")));
    }

    #[tokio::test]
    async fn reports_an_unreadable_payload() {
        let err = fetch(200, "not-json").await;
        assert!(matches!(err, ResolveError::Upstream("yandex_bad_response")));
    }

    #[tokio::test]
    async fn does_not_follow_a_redirect_off_the_api_origin() {
        let trap = TcpListener::bind("127.0.0.1:0").await.expect("trap");
        let trap_addr = trap.local_addr().expect("trap address");
        let location = format!("location: http://{trap_addr}/steal\r\n");
        let (base, recorded) = serve(302, &location, "").await;
        let provider = YandexMusic::with_base(base);
        let url = Url::parse("https://music.yandex.ru/album/10/track/20").expect("link");
        let header = HeaderValue::from_static("secret-token");
        let err = provider
            .metadata(&url, Some(&header))
            .await
            .expect_err("redirect");
        assert!(matches!(err, ResolveError::Upstream("yandex_unavailable")));

        let followed = timeout(Duration::from_millis(200), trap.accept()).await;
        assert!(
            followed.is_err(),
            "token request reached the redirect target"
        );
        let _ = recorded.await;
    }

    async fn fetch(status: u16, body: &str) -> ResolveError {
        let (base, recorded) = serve(status, "", body).await;
        let provider = YandexMusic::with_base(base);
        let url = Url::parse("https://music.yandex.ru/album/10/track/20").expect("link");
        let header = HeaderValue::from_static("secret-token");
        let err = provider
            .metadata(&url, Some(&header))
            .await
            .expect_err("failure");
        let _ = recorded.await;
        err
    }

    /// Serves one HTTP/1.1 response and returns the raw request.
    async fn serve(
        status: u16,
        extra_headers: &str,
        body: &str,
    ) -> (Url, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
        let address = listener.local_addr().expect("address");
        let extra_headers = extra_headers.to_owned();
        let body = body.to_owned();
        let recorded = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut buf = Vec::new();
            let mut tmp = [0u8; 2048];
            let raw = loop {
                if let Some(size) = complete_request(&buf) {
                    break String::from_utf8(buf[..size].to_vec()).expect("http request is ascii");
                }
                let read = socket.read(&mut tmp).await.expect("read");
                if read == 0 {
                    break String::from_utf8(buf).expect("http request is ascii");
                }
                buf.extend_from_slice(&tmp[..read]);
            };
            let reason = match status {
                200 => "OK",
                302 => "Found",
                401 => "Unauthorized",
                404 => "Not Found",
                _ => "Error",
            };
            let response = format!(
                "HTTP/1.1 {status} {reason}\r\n{extra_headers}content-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            socket
                .write_all(response.as_bytes())
                .await
                .expect("write response");
            let _ = socket.shutdown().await;
            raw
        });
        let base = Url::parse(&format!("http://{address}")).expect("mock origin");
        (base, recorded)
    }

    fn complete_request(buf: &[u8]) -> Option<usize> {
        let end = buf.windows(4).position(|window| window == b"\r\n\r\n")?;
        let head = std::str::from_utf8(&buf[..end]).ok()?;
        let length = content_length(head)?;
        let size = end + 4 + length;
        (buf.len() >= size).then_some(size)
    }

    fn content_length(head: &str) -> Option<usize> {
        for line in head.lines() {
            let Some((name, value)) = line.split_once(':') else {
                continue;
            };
            if name.eq_ignore_ascii_case("content-length") {
                return value.trim().parse().ok();
            }
        }
        Some(0)
    }

    fn header_value<'a>(headers: &'a str, name: &str) -> Option<&'a str> {
        headers.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case(name).then(|| value.trim())
        })
    }
}
