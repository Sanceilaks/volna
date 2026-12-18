use std::{future::Future, pin::Pin};

use http::HeaderMap;
use url::Url;

use crate::{
    Album, Metadata, ResolveError, SearchQuery, SearchTrack,
    stream::{AudioFormat, AudioRequest, AudioStream, OpenAudioFuture},
};

/// A provider operation that Axum can await on a multithreaded runtime.
///
/// The future is boxed only after selection, allowing a registry to hold
/// different provider types without allocating a future for each candidate.
pub type MetadataFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Metadata, ResolveError>> + Send + 'a>>;

/// Playlist metadata, or `None` when the URL is not a playlist.
pub type PlaylistFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<Vec<Metadata>>, ResolveError>> + Send + 'a>>;

/// A metadata-only, limited search page.
pub type SearchFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Vec<SearchTrack>, ResolveError>> + Send + 'a>>;
/// An ordered complete album, or `None` when the URL is not an album.
pub type AlbumFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<Album>, ResolveError>> + Send + 'a>>;

/// Adapter for a source of media metadata and audio.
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
    /// Open with optional byte boundaries. Unsupported adapters ignore ranges
    /// and return a full representation; they must never discard a prefix.
    /// Adapters must verify status, identity, total and boundaries before
    /// attaching partial metadata. A changed If-Range validator requires a full body.
    fn open_audio_request<'a>(
        &'a self,
        url: &'a Url,
        credential: Option<&'a http::HeaderValue>,
        format: AudioFormat,
        _request: AudioRequest,
    ) -> OpenAudioFuture<'a> {
        self.open_audio_as(url, credential, format)
    }

    /// Stable source name used for explicit search selection; empty means URL-only.
    fn source(&self) -> &'static str {
        ""
    }

    /// Metadata-only discovery. Unsupported discovery is an error, never an empty page.
    fn search<'a>(
        &'a self,
        _query: &'a SearchQuery,
        _credential: Option<&'a http::HeaderValue>,
    ) -> SearchFuture<'a> {
        Box::pin(async { Err(ResolveError::NotImplemented) })
    }

    /// Recognize album URLs before track resolution. Non-album URLs return `None`.
    fn album<'a>(
        &'a self,
        _url: &'a Url,
        _credential: Option<&'a http::HeaderValue>,
    ) -> AlbumFuture<'a> {
        Box::pin(async { Ok(None) })
    }

    /// Checks whether this adapter owns the URL. This check performs no I/O.
    fn supports(&self, url: &Url) -> bool;

    /// Resolves an ordered playlist without opening audio.
    ///
    /// Return `None` for track URLs. Credentials follow the same request-scoped
    /// rules as [`Self::metadata`]. The default does not recognize playlists.
    fn playlist<'a>(
        &'a self,
        _url: &'a Url,
        _credential: Option<&'a http::HeaderValue>,
    ) -> PlaylistFuture<'a> {
        Box::pin(async { Ok(None) })
    }

    /// Header carrying this provider's caller-supplied credential, if any.
    ///
    /// The registry reads this header only after selecting the provider.
    /// Adapters receive just this value and decide whether it is valid.
    fn credential_header(&self) -> Option<&'static str> {
        None
    }

    /// Canonical URL for a metadata lookup, when the adapter defines one.
    ///
    /// The URL must identify the same item and contain no credentials.
    /// The default uses the original URL's scheme, host, and path.
    /// This check performs no I/O.
    fn metadata_url(&self, _url: &Url) -> Result<Option<Url>, ResolveError> {
        Ok(None)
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

    /// Opens an encoded audio stream for a URL accepted by [`Self::supports`].
    ///
    /// Validate credentials, resolve the audio representation, and open the
    /// source before returning success. The returned stream owns the source
    /// reader and yields bytes as the consumer polls it.
    ///
    /// # Errors
    ///
    /// Opening errors are returned as [`ResolveError`]. Once opened, read
    /// errors are delivered through the stream. The default reports
    /// [`ResolveError::NotImplemented`].
    fn open_audio<'a>(
        &'a self,
        _url: &'a Url,
        _credential: Option<&'a http::HeaderValue>,
    ) -> OpenAudioFuture<'a> {
        Box::pin(async { Err(ResolveError::NotImplemented) })
    }

    /// Open an audio representation in the requested format.
    ///
    /// The default checks the stream returned by [`Self::open_audio`].
    /// Providers with multiple representations can select a compatible one
    /// before opening its upstream body.
    fn open_audio_as<'a>(
        &'a self,
        url: &'a Url,
        credential: Option<&'a http::HeaderValue>,
        format: AudioFormat,
    ) -> OpenAudioFuture<'a> {
        Box::pin(async move {
            let audio = self.open_audio(url, credential).await?;
            if !format.accepts(audio.content_type()) {
                return Err(ResolveError::AudioFormatUnavailable);
            }
            Ok(audio)
        })
    }
}

/// Registry of the providers enabled by the application.
///
/// Register adapters at startup. When several adapters accept the same URL,
/// the first registered adapter owns the request, including any error it emits.
/// Cloning takes a registration snapshot and shares adapter instances/HTTP clients.
#[derive(Clone, Default)]
pub struct Providers {
    adapters: Vec<std::sync::Arc<dyn Provider>>,
}

impl Providers {
    /// Route request-scoped range options only to the selected adapter.
    pub async fn open_audio_request(
        &self,
        input: &str,
        headers: &HeaderMap,
        format: AudioFormat,
        request: AudioRequest,
    ) -> Result<AudioStream, ResolveError> {
        let (provider, url) = self.select(input)?;
        provider
            .open_audio_request(
                &url,
                provider_credential(provider, headers),
                format,
                request,
            )
            .await
    }

    /// Search exactly one named adapter; credentials never reach other adapters.
    pub async fn search(
        &self,
        source: &str,
        query: &SearchQuery,
        headers: &HeaderMap,
    ) -> Result<Vec<SearchTrack>, ResolveError> {
        let provider = self
            .adapters
            .iter()
            .find(|provider| !source.is_empty() && provider.source() == source)
            .ok_or(ResolveError::UnsupportedSource)?;
        let tracks = provider
            .search(query, provider_credential(provider.as_ref(), headers))
            .await?;
        let mut seen = std::collections::HashSet::new();
        Ok(tracks
            .into_iter()
            .filter(|track| seen.insert((track.metadata.source, track.metadata.id.clone())))
            .take(query.limit())
            .collect())
    }

    /// Resolve an album through its owning adapter, without opening audio.
    /// Non-album URLs return `None`; invalid URLs and catalog failures are errors.
    pub async fn album(
        &self,
        input: &str,
        headers: &HeaderMap,
    ) -> Result<Option<Album>, ResolveError> {
        let (provider, url) = self.select(input)?;
        provider
            .album(&url, provider_credential(provider, headers))
            .await
    }

    /// Resolves a playlist through its owning adapter, or returns `None` for a track.
    /// Applies the same URL validation and credential selection as [`Self::metadata`].
    pub async fn playlist(
        &self,
        input: &str,
        headers: &HeaderMap,
    ) -> Result<Option<Vec<Metadata>>, ResolveError> {
        let (provider, url) = self.select(input)?;
        provider
            .playlist(&url, provider_credential(provider, headers))
            .await
    }

    /// Adds an adapter after those already registered.
    pub fn register(&mut self, provider: impl Provider + 'static) {
        self.adapters.push(std::sync::Arc::new(provider));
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
        let (provider, url) = self.select(input)?;
        provider
            .metadata(&url, provider_credential(provider, headers))
            .await
    }

    /// Identity of a metadata lookup after the same URL checks as [`Self::metadata`].
    ///
    /// The URL part uses the adapter's canonical URL when available and
    /// otherwise uses the original scheme, host, and path. The credential is the selected
    /// provider's header value when the caller sent one. Hash that value before
    /// writing it to a shared cache. This method performs no provider I/O.
    ///
    /// # Errors
    ///
    /// Returns URL validation, provider selection, or canonicalization errors.
    pub fn metadata_identity(
        &self,
        input: &str,
        headers: &HeaderMap,
    ) -> Result<MetadataIdentity, ResolveError> {
        let (provider, url) = self.select(input)?;
        let cache_url = match provider.metadata_url(&url)? {
            Some(canonical) => canonical.into(),
            None => {
                let host = url.host_str().unwrap_or("");
                format!("{}://{host}{}", url.scheme(), url.path())
            }
        };
        Ok(MetadataIdentity {
            url: cache_url,
            credential: provider_credential(provider, headers)
                .map(|value| value.as_bytes().to_vec()),
        })
    }

    /// Opens audio from the provider selected for this URL.
    ///
    /// # Errors
    ///
    /// Applies the same URL validation and provider selection as
    /// [`Self::metadata`], then returns any error from [`Provider::open_audio`].
    pub async fn open_audio(
        &self,
        input: &str,
        headers: &HeaderMap,
    ) -> Result<AudioStream, ResolveError> {
        let (provider, url) = self.select(input)?;
        provider
            .open_audio(&url, provider_credential(provider, headers))
            .await
    }

    /// Select a provider and open an audio representation in the requested format.
    pub async fn open_audio_as(
        &self,
        input: &str,
        headers: &HeaderMap,
        format: AudioFormat,
    ) -> Result<AudioStream, ResolveError> {
        let (provider, url) = self.select(input)?;
        provider
            .open_audio_as(&url, provider_credential(provider, headers), format)
            .await
    }

    fn select(&self, input: &str) -> Result<(&dyn Provider, Url), ResolveError> {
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

        Ok((provider.as_ref(), url))
    }
}

/// Canonical URL of a metadata lookup, plus the raw credential header.
///
/// The credential bytes are not a cache key. Callers that remember a lookup
/// in a shared store hash them and discard this value.
pub struct MetadataIdentity {
    url: String,
    credential: Option<Vec<u8>>,
}

impl MetadataIdentity {
    /// URL used as the metadata lookup key.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Provider credential header for this request, when the caller sent one.
    pub fn credential(&self) -> Option<&[u8]> {
        self.credential.as_deref()
    }
}

fn provider_credential<'a>(
    provider: &dyn Provider,
    headers: &'a HeaderMap,
) -> Option<&'a http::HeaderValue> {
    provider
        .credential_header()
        .and_then(|name| headers.get(name))
}

#[cfg(test)]
mod tests {
    use http::{HeaderMap, HeaderValue};
    use url::Url;

    use super::{MetadataFuture, Provider, Providers};

    struct Example;

    impl Provider for Example {
        fn supports(&self, url: &Url) -> bool {
            url.host_str() == Some("media.example")
        }

        fn credential_header(&self) -> Option<&'static str> {
            Some("x-token")
        }

        fn metadata<'a>(&'a self, _: &'a Url, _: Option<&'a HeaderValue>) -> MetadataFuture<'a> {
            Box::pin(async { unreachable!("identity does not fetch metadata") })
        }
    }

    #[test]
    fn metadata_identity_keeps_the_path_and_the_credential_bytes() {
        let mut providers = Providers::default();
        providers.register(Example);
        let mut headers = HeaderMap::new();
        headers.insert("x-token", HeaderValue::from_static("secret-token"));
        let identity = providers
            .metadata_identity(
                "https://media.example/album/10/track/20?utm=copy#part",
                &headers,
            )
            .expect("identity");
        assert_eq!(identity.url(), "https://media.example/album/10/track/20");
        assert_eq!(identity.credential(), Some(b"secret-token".as_slice()));

        let without = providers
            .metadata_identity("https://media.example/track/20", &HeaderMap::new())
            .expect("identity");
        assert_eq!(without.credential(), None);
    }
}
