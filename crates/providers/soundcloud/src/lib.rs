//! SoundCloud adapter for Volna.

use std::sync::LazyLock;

use http::HeaderValue;
use regex::Regex;
use url::Url;
use volna_core::{MetadataFuture, Provider, ResolveError};

static HOST_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\A(?:www\.|on\.)?soundcloud\.com\z")
        .expect("SoundCloud host pattern is a valid regex")
});

/// SoundCloud provider scaffold for public links, including share links.
///
/// The adapter currently reports [`ResolveError::NotImplemented`].
pub struct SoundCloud;

impl Provider for SoundCloud {
    fn supports(&self, url: &Url) -> bool {
        url.host_str()
            .is_some_and(|host| HOST_PATTERN.is_match(host))
    }

    fn metadata<'a>(&'a self, _: &'a Url, _: Option<&'a HeaderValue>) -> MetadataFuture<'a> {
        Box::pin(async { Err(ResolveError::NotImplemented) })
    }
}
