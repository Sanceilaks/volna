//! Failures of one track lookup or audio open, before they become public resolve errors.

use volna_core::ResolveError;

/// What went wrong while turning a SoundCloud link into metadata or an audio stream.
#[derive(Debug)]
pub(crate) enum Failure {
    /// The host is SoundCloud, but the path is not one track.
    UnsupportedPath,
    /// The API has no track for this link.
    NotFound,
    /// The API or the file host could not be reached, or left its allowed host.
    Unavailable,
    /// The response was not a payload this adapter can use.
    BadResponse,
    /// The API rejected the cached public client id.
    ///
    /// This is not a listener credential. The caller loads a fresh id and retries once.
    ClientRejected,
}

impl Failure {
    /// Maps a lookup failure to the public code the HTTP API returns.
    pub(crate) fn into_resolve(self) -> ResolveError {
        match self {
            Self::UnsupportedPath => ResolveError::UnsupportedPath("soundcloud_unsupported_path"),
            Self::NotFound => ResolveError::NotFound("soundcloud_not_found"),
            Self::Unavailable | Self::ClientRejected => {
                ResolveError::Upstream("soundcloud_unavailable")
            }
            Self::BadResponse => ResolveError::Upstream("soundcloud_bad_response"),
        }
    }
}
