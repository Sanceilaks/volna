use std::{
    fmt,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use reqwest::{Response, StatusCode};
use url::Url;
use volna_core::ResolveError;

use super::{PLAYBACK_RESTRICTED, UNAVAILABLE};

static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy)]
pub(super) struct Request<'a> {
    pub(super) id: u64,
    pub(super) video_id: &'a str,
    operation: &'static str,
    started: Instant,
}

impl<'a> Request<'a> {
    pub(super) fn start(video_id: &'a str, operation: &'static str) -> Self {
        let request = Self {
            id: NEXT_REQUEST.fetch_add(1, Ordering::Relaxed),
            video_id,
            operation,
            started: Instant::now(),
        };
        log::debug!("youtube.request.started {request}");
        request
    }

    pub(super) fn finish<T>(&self, result: Result<T, ResolveError>) -> Result<T, ResolveError> {
        log::debug!(
            "youtube.request.finished {self} result={} elapsed_ms={}",
            result.as_ref().map_or_else(|error| error.code(), |_| "ok"),
            self.started.elapsed().as_millis()
        );
        result
    }

    pub(super) fn transport(self, stage: &str, error: &reqwest::Error) -> ResolveError {
        log::debug!(
            "youtube.upstream.failed {self} stage={stage} reason={}",
            transport_reason(error)
        );
        UNAVAILABLE
    }

    pub(super) fn http(self, stage: &str, response: &Response, started: Instant) {
        log::debug!(
            "youtube.upstream.response {self} stage={stage} status={} host={} bytes={:?} retry_after_secs={:?} elapsed_ms={}",
            response.status().as_u16(),
            response.url().host_str().unwrap_or("-"),
            response.content_length(),
            retry_after_secs(response),
            started.elapsed().as_millis()
        );
    }
}

impl fmt::Display for Request<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "request_id={} video_id={} operation={}",
            self.id, self.video_id, self.operation
        )
    }
}

pub(super) fn transport_reason(error: &reqwest::Error) -> &'static str {
    if error.is_timeout() {
        "timeout"
    } else if error.is_redirect() {
        "redirect"
    } else if error.is_connect() {
        "connect"
    } else if error.is_body() {
        "body"
    } else if error.is_decode() {
        "decode"
    } else {
        "transport"
    }
}

pub(super) fn check_status(status: StatusCode) -> Result<(), ResolveError> {
    match status {
        status if status.is_success() => Ok(()),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(PLAYBACK_RESTRICTED),
        _ => Err(UNAVAILABLE),
    }
}

/// Report a reason only when the upstream provides a recognizable explanation.
/// Arbitrary response text can embed session data or media URLs.
pub(super) fn upstream_reason(text: &str) -> Option<&'static str> {
    let text = text.to_ascii_lowercase();
    [
        ("not a bot", "bot_check"),
        ("rate limit", "rate_limit"),
        ("too many requests", "rate_limit"),
        ("po token", "po_token"),
        ("proof of origin", "po_token"),
        ("expired", "expired"),
        ("invalid signature", "invalid_signature"),
        ("signature mismatch", "invalid_signature"),
        ("age-restricted", "age_restricted"),
        ("confirm your age", "age_restricted"),
        ("not available in your country", "region_restricted"),
        (
            "not made this video available in your country",
            "region_restricted",
        ),
        ("private video", "private_video"),
        ("members-only", "members_only"),
        ("sign in", "sign_in_required"),
        ("access denied", "access_denied"),
        ("forbidden", "forbidden"),
        ("video unavailable", "video_unavailable"),
    ]
    .into_iter()
    .find_map(|(phrase, reason)| text.contains(phrase).then_some(reason))
}

pub(super) async fn response_reason(response: &mut Response) -> &'static str {
    const SAMPLE: usize = 4096;
    let read = tokio::time::timeout(Duration::from_millis(250), async {
        let mut sample = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            let count = chunk.len().min(SAMPLE - sample.len());
            sample.extend_from_slice(&chunk[..count]);
            if sample.len() == SAMPLE {
                break;
            }
        }
        Ok::<_, reqwest::Error>(sample)
    });
    match read.await {
        Ok(Ok(sample)) if sample.is_empty() => "empty_body",
        Ok(Ok(sample)) => {
            upstream_reason(&String::from_utf8_lossy(&sample)).unwrap_or("unclassified")
        }
        Ok(Err(_)) => "body_read_failed",
        Err(_) => "body_read_timeout",
    }
}

pub(super) fn retry_after_secs(response: &Response) -> Option<u64> {
    response
        .headers()
        .get(http::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .parse()
        .ok()
}

pub(super) fn url_lifetime_secs(url: &Url) -> Option<i64> {
    let expires: i64 = url
        .query_pairs()
        .find_map(|(key, value)| (key == "expire").then(|| value.parse().ok()).flatten())?;
    let now = i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs()).ok()?;
    Some(expires.saturating_sub(now))
}

pub(super) fn player_revision(url: &Url) -> &str {
    url.path()
        .strip_prefix("/s/player/")
        .and_then(|path| path.split_once('/'))
        .map(|(revision, _)| revision)
        .filter(|revision| {
            revision.len() == 8 && revision.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
        .unwrap_or("-")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_only_recognized_reasons_even_if_text_contains_credentials() {
        assert_eq!(
            upstream_reason("Sign in to confirm you’re not a bot. https://example.com/?sig=secret"),
            Some("bot_check")
        );
        assert_eq!(
            upstream_reason("unknown token=secret\nnext forged line"),
            None
        );
    }

    #[tokio::test]
    async fn differentiates_empty_recognized_and_unclassified_cdn_errors() {
        for (body, expected) in [
            ("", "empty_body"),
            (
                "Forbidden: invalid signature; sig=secret",
                "invalid_signature",
            ),
            ("https://cdn.example/path?sig=secret", "unclassified"),
        ] {
            let mut response = Response::from(
                http::Response::builder()
                    .status(403)
                    .body(body)
                    .expect("fixture response"),
            );
            assert_eq!(response_reason(&mut response).await, expected);
        }
    }
}
