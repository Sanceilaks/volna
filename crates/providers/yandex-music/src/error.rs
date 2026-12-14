//! Failures of one track lookup or audio open, before they become public resolve errors.

use volna_core::ResolveError;

/// What went wrong while turning a track link into metadata or an audio stream.
#[derive(Debug)]
pub(crate) enum Failure {
    /// The source rejected the token.
    Unauthorized,
    /// The catalog has no track with this id.
    NotFound,
    /// The Yandex Music host is right, but the path is not one track.
    UnsupportedPath,
    /// The catalog could not be reached, or refused to stay on its own host.
    Unavailable,
    /// The catalog answered with a payload this adapter cannot use.
    BadResponse,
}

impl Failure {
    /// Maps a lookup failure to the public code the HTTP API returns.
    pub(crate) fn into_resolve(self) -> ResolveError {
        match self {
            Self::Unauthorized => ResolveError::RejectedCredentials("invalid_yandex_token"),
            Self::NotFound => ResolveError::NotFound("yandex_not_found"),
            Self::UnsupportedPath => ResolveError::UnsupportedPath("yandex_unsupported_path"),
            Self::Unavailable => ResolveError::Upstream("yandex_unavailable"),
            Self::BadResponse => ResolveError::Upstream("yandex_bad_response"),
        }
    }
}
