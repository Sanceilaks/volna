//! Shared metadata, audio streaming, and provider contracts.
//!
//! [`Providers`] routes URLs to registered adapters. Each adapter owns its URL
//! matching and credential policy. HTTP response formats belong to the server.

mod log_url;
mod provider;
mod stream;

pub use log_url::loggable_url;
pub use provider::{MetadataFuture, MetadataIdentity, PlaylistFuture, Provider, Providers};
pub use stream::{AudioFormat, AudioStream, OpenAudioFuture};

use serde::Serialize;

/// Normalized metadata for one media item.
///
/// The pair of [`source`](Self::source) and [`id`](Self::id) identifies an item.
/// Missing optional fields serialize as JSON `null`.
///
/// # Examples
///
/// ```
/// use volna_core::Metadata;
///
/// let track = Metadata {
///     id: "track-42".into(),
///     source: "example",
///     title: "Night Tide".into(),
///     artist: Some("Harbor".into()),
///     duration_ms: Some(185_000),
///     artwork_url: None,
/// };
///
/// assert_eq!((track.source, track.id.as_str()), ("example", "track-42"));
/// assert_eq!(track.duration_ms, Some(185_000));
/// ```
#[derive(Debug, Serialize)]
pub struct Metadata {
    /// Stable media identifier within the provider's namespace.
    pub id: String,
    /// Stable machine-readable name of the provider.
    pub source: &'static str,
    /// Display title supplied by the source.
    pub title: String,
    /// Artist or creator name as supplied by the source, when available.
    pub artist: Option<String>,
    /// Duration in milliseconds, when known.
    pub duration_ms: Option<u64>,
    /// URL of the artwork, when available.
    pub artwork_url: Option<String>,
}

/// Failures reported while selecting a provider or opening a media operation.
///
/// `Display` prints the same public code the HTTP API returns.
#[derive(Debug)]
pub enum ResolveError {
    /// The input is not a supported kind of HTTP URL.
    InvalidUrl,
    /// No registered provider recognizes the URL.
    UnsupportedSource,
    /// The selected provider requires a credential. The payload is a public error code.
    CredentialsRequired(&'static str),
    /// The supplied credential is malformed. The payload is a public error code.
    InvalidCredentials(&'static str),
    /// The source refused the caller-supplied credential. The payload is a public error code.
    RejectedCredentials(&'static str),
    /// The provider recognized the source, but not this path. The payload is a public error code.
    UnsupportedPath(&'static str),
    /// The source has no media item for the URL. The payload is a public error code.
    NotFound(&'static str),
    /// The source was unreachable or returned a payload the provider cannot use.
    /// The payload is a public error code.
    Upstream(&'static str),
    /// No available audio representation matches the requested format.
    AudioFormatUnavailable,
    /// The selected provider has yet to implement the requested operation.
    NotImplemented,
}

impl ResolveError {
    /// Machine-readable code the HTTP API returns for this failure.
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidUrl => "invalid_url",
            Self::UnsupportedSource => "unsupported_source",
            Self::CredentialsRequired(code)
            | Self::InvalidCredentials(code)
            | Self::RejectedCredentials(code)
            | Self::UnsupportedPath(code)
            | Self::NotFound(code)
            | Self::Upstream(code) => code,
            Self::AudioFormatUnavailable => "audio_format_unavailable",
            Self::NotImplemented => "not_implemented",
        }
    }
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.code())
    }
}

impl std::error::Error for ResolveError {}
