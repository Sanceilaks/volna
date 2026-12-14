//! Yandex Music adapter for Volna.

use std::sync::LazyLock;

use http::HeaderValue;
use regex::Regex;
use url::Url;
use volna_core::{MetadataFuture, Provider, ResolveError};

static HOST_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\Amusic\.yandex\.(?:ru|com)\z")
        .expect("Yandex Music host pattern is a valid regex")
});

/// Yandex Music provider scaffold with caller-supplied credentials.
///
/// `X-Yandex-Music-Token` carries a token scoped to one request. A valid header
/// currently reaches the [`ResolveError::NotImplemented`] placeholder.
pub struct YandexMusic;

impl Provider for YandexMusic {
    fn supports(&self, url: &Url) -> bool {
        url.host_str()
            .is_some_and(|host| HOST_PATTERN.is_match(host))
    }

    fn credential_header(&self) -> Option<&'static str> {
        Some("x-yandex-music-token")
    }

    fn metadata<'a>(
        &'a self,
        _: &'a Url,
        credential: Option<&'a HeaderValue>,
    ) -> MetadataFuture<'a> {
        Box::pin(async move {
            let token = credential
                .map(HeaderValue::to_str)
                .transpose()
                .map_err(|_| ResolveError::InvalidCredentials("invalid_yandex_token_header"))?;

            // Test for blank input while keeping the original token intact.
            if token.is_none_or(|value| value.trim().is_empty()) {
                return Err(ResolveError::CredentialsRequired("yandex_token_required"));
            }

            Err(ResolveError::NotImplemented)
        })
    }
}
