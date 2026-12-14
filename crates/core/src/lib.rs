//! Shared metadata types and the contract implemented by Volna's media providers.
//!
//! [`Providers`] routes URLs to registered adapters. Each adapter owns its URL
//! matching and credential policy. HTTP response formats belong to the server.

mod provider;

pub use provider::{MetadataFuture, Provider, Providers};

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

/// Failures reported during provider selection or metadata resolution.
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
    /// The selected provider has yet to implement metadata resolution.
    NotImplemented,
}
