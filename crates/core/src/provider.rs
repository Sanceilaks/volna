use std::{future::Future, pin::Pin};

use http::HeaderMap;
use url::Url;

use crate::{Metadata, ResolveError};

/// A provider operation that Axum can await on a multithreaded runtime.
///
/// The future is boxed only after selection, allowing a registry to hold
/// different provider types without allocating a future for each candidate.
pub type MetadataFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Metadata, ResolveError>> + Send + 'a>>;

/// Adapter for a source of media metadata.
///
/// # Examples
///
/// A dependency-free adapter can return fixture metadata and use the same
/// registry as a network-backed provider.
///
/// ```
/// use http::{HeaderMap, HeaderValue};
/// use url::Url;
/// use volna_core::{Metadata, MetadataFuture, Provider, Providers, ResolveError};
///
/// struct Example;
///
/// impl Provider for Example {
///     fn supports(&self, url: &Url) -> bool {
///         url.host_str() == Some("media.example")
///     }
///
///     fn metadata<'a>(&'a self, url: &'a Url, _: Option<&'a HeaderValue>) -> MetadataFuture<'a> {
///         Box::pin(async move {
///             Ok(Metadata {
///                 id: url.path().trim_start_matches('/').into(),
///                 source: "example",
///                 title: "Night Tide".into(),
///                 artist: None,
///                 duration_ms: Some(185_000),
///                 artwork_url: None,
///             })
///         })
///     }
/// }
///
/// async fn resolve() -> Result<Metadata, ResolveError> {
///     let mut providers = Providers::default();
///     providers.register(Example);
///     providers.metadata("https://media.example/track-42", &HeaderMap::new()).await
/// }
/// ```
pub trait Provider: Send + Sync {
    /// Checks whether this adapter owns the URL. This check performs no I/O.
    fn supports(&self, url: &Url) -> bool;

    /// Header carrying this provider's caller-supplied credential, if any.
    ///
    /// The registry reads this header only after selecting the provider.
    /// Adapters receive just this value and decide whether it is valid.
    fn credential_header(&self) -> Option<&'static str> {
        None
    }

    /// Resolves metadata for a URL accepted by [`Self::supports`].
    ///
    /// The future may borrow the URL and credential until the operation ends.
    /// Keep credential values out of errors, logs and shared caches.
    fn metadata<'a>(
        &'a self,
        url: &'a Url,
        credential: Option<&'a http::HeaderValue>,
    ) -> MetadataFuture<'a>;
}

/// Registry of the providers enabled by the application.
///
/// Register adapters at startup. When several adapters accept the same URL,
/// the first registered adapter owns the request, including any error it emits.
#[derive(Default)]
pub struct Providers {
    adapters: Vec<Box<dyn Provider>>,
}

impl Providers {
    /// Adds an adapter after those already registered.
    pub fn register(&mut self, provider: impl Provider + 'static) {
        self.adapters.push(Box::new(provider));
    }

    /// Parses the input, selects the matching adapter and resolves metadata.
    ///
    /// # Errors
    ///
    /// Returns [`ResolveError::InvalidUrl`] for malformed URLs, non-HTTP schemes,
    /// embedded credentials or non-default ports. Returns
    /// [`ResolveError::UnsupportedSource`] when no provider claims the URL.
    /// Provider errors are returned directly.
    pub async fn metadata(
        &self,
        input: &str,
        headers: &HeaderMap,
    ) -> Result<Metadata, ResolveError> {
        let url = Url::parse(input).map_err(|_| ResolveError::InvalidUrl)?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.port().is_some()
        {
            return Err(ResolveError::InvalidUrl);
        }

        let provider = self
            .adapters
            .iter()
            .find(|provider| provider.supports(&url))
            .ok_or(ResolveError::UnsupportedSource)?;

        let credential = provider
            .credential_header()
            .and_then(|name| headers.get(name));
        provider.metadata(&url, credential).await
    }
}
