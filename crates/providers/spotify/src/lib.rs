//! Spotify Web API catalog with request-scoped tokens and injected track playback.

mod api;
#[cfg(test)]
mod fixture_tests;
mod playback;
mod playlist;
mod search;

use std::time::Duration;

use http::HeaderValue;
use reqwest::{Client, redirect::Policy};
use url::Url;
use volna_core::{AudioFormat, Metadata, MetadataFuture, OpenAudioFuture, Provider, ResolveError};

const HOST: &str = "open.spotify.com";
const ID_LENGTH: usize = 22;
const ORIGIN: &str = "https://open.spotify.com";
const BAD_RESPONSE: ResolveError = ResolveError::Upstream("spotify_bad_response");
const UNAVAILABLE: ResolveError = ResolveError::Upstream("spotify_unavailable");
const NOT_FOUND: ResolveError = ResolveError::NotFound("spotify_not_found");
const BAD_PATH: ResolveError = ResolveError::UnsupportedPath("spotify_unsupported_path");
const NO_AUDIO_MATCH: ResolveError = ResolveError::NotFound("spotify_youtube_no_match");

type OpenMatch =
    dyn Fn(Metadata, Option<String>, AudioFormat) -> OpenAudioFuture<'static> + Send + Sync;

/// Spotify track metadata with an injected audio lookup.
pub struct Spotify {
    http: Client,
    open_match: Box<OpenMatch>,
    api_base: Url,
}

impl Spotify {
    /// Use registered SoundCloud discovery/audio before the supplied YouTube lookup.
    /// The registry snapshot shares adapter clients, but must not contain this adapter.
    pub fn with_playback(
        providers: volna_core::Providers,
        youtube: impl Fn(Metadata, Option<String>, AudioFormat) -> OpenAudioFuture<'static>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self::with_playback_and_transport(&volna_core::OutboundRoute::default(), providers, youtube)
            .expect("Spotify HTTP client builds")
    }

    /// Use the configured catalog route and registered playback adapters.
    /// The registry snapshot must not contain this adapter.
    pub fn with_playback_and_transport(
        route: &volna_core::OutboundRoute,
        providers: volna_core::Providers,
        youtube: impl Fn(Metadata, Option<String>, AudioFormat) -> OpenAudioFuture<'static>
        + Send
        + Sync
        + 'static,
    ) -> reqwest::Result<Self> {
        let playback = std::sync::Arc::new(playback::Playback::new(providers, Box::new(youtube)));
        Self::with_transport(route, move |track, artist, format| {
            let playback = std::sync::Arc::clone(&playback);
            Box::pin(async move { playback.open(track, artist, format).await })
        })
    }

    /// Build a Web API client. Each call supplies its own Spotify token.
    pub fn new(
        open_match: impl Fn(Metadata, Option<String>, AudioFormat) -> OpenAudioFuture<'static>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self::with_transport(&volna_core::OutboundRoute::default(), open_match)
            .expect("Spotify HTTP client builds")
    }

    /// Routes catalog requests independently of the injected audio lookup.
    pub fn with_transport(
        route: &volna_core::OutboundRoute,
        open_match: impl Fn(Metadata, Option<String>, AudioFormat) -> OpenAudioFuture<'static>
        + Send
        + Sync
        + 'static,
    ) -> reqwest::Result<Self> {
        let http = route
            .apply(Client::builder())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .redirect(Policy::none())
            .build()?;
        Ok(Self {
            http,
            open_match: Box::new(open_match),
            api_base: Url::parse(api::API_ORIGIN).expect("constant Spotify API URL"),
        })
    }
}

impl Provider for Spotify {
    fn source(&self) -> &'static str {
        "spotify"
    }

    fn credential_header(&self) -> Option<&'static str> {
        Some("x-spotify-token")
    }

    fn search<'a>(
        &'a self,
        query: &'a volna_core::SearchQuery,
        credential: Option<&'a HeaderValue>,
    ) -> volna_core::SearchFuture<'a> {
        Box::pin(self.discover(query, credential))
    }

    fn album<'a>(
        &'a self,
        url: &'a Url,
        credential: Option<&'a HeaderValue>,
    ) -> volna_core::AlbumFuture<'a> {
        Box::pin(self.resolve_album(url, credential))
    }

    fn playlist<'a>(
        &'a self,
        url: &'a Url,
        credential: Option<&'a HeaderValue>,
    ) -> volna_core::PlaylistFuture<'a> {
        Box::pin(self.resolve_playlist(url, credential))
    }

    fn supports(&self, url: &Url) -> bool {
        url.host_str() == Some(HOST)
    }

    fn metadata_url(&self, url: &Url) -> Result<Option<Url>, ResolveError> {
        let id = track_id(url)?;
        let mut canonical = Url::parse(ORIGIN).expect("constant Spotify origin");
        canonical.set_path(&format!("/track/{id}"));
        Ok(Some(canonical))
    }

    fn metadata<'a>(
        &'a self,
        url: &'a Url,
        credential: Option<&'a HeaderValue>,
    ) -> MetadataFuture<'a> {
        Box::pin(async move {
            self.lookup(track_id(url)?, credential)
                .await
                .map(|track| track.metadata)
        })
    }

    fn open_audio<'a>(
        &'a self,
        url: &'a Url,
        credential: Option<&'a HeaderValue>,
    ) -> OpenAudioFuture<'a> {
        self.open_audio_as(url, credential, AudioFormat::Original)
    }

    fn open_audio_as<'a>(
        &'a self,
        url: &'a Url,
        credential: Option<&'a HeaderValue>,
        format: AudioFormat,
    ) -> OpenAudioFuture<'a> {
        Box::pin(async move {
            let id = track_id(url)?;
            let track = self.lookup(id, credential).await?;
            let result = (self.open_match)(track.metadata, track.primary_artist, format).await;
            result.map_err(|error| {
                let error = match error {
                    ResolveError::NotFound("youtube_no_music_match") => NO_AUDIO_MATCH,
                    error => error,
                };
                log::debug!(
                    "spotify.playback.failed track_id={} reason={}",
                    id,
                    error.code()
                );
                error
            })
        })
    }
}

fn track_id(url: &Url) -> Result<&str, ResolveError> {
    item_id(url, "track")
}

fn item_id<'a>(url: &'a Url, kind: &str) -> Result<&'a str, ResolveError> {
    let mut segments = url.path_segments().ok_or(BAD_PATH)?;
    let first = segments.next();
    let track = match first {
        Some(prefix) if prefix.starts_with("intl-") || prefix == "embed" => segments.next(),
        _ => first,
    };
    let id = segments.next().filter(|id| valid_id(id));
    if track != Some(kind) || segments.next().is_some() {
        return Err(BAD_PATH);
    }
    id.ok_or(BAD_PATH)
}

fn valid_id(id: &str) -> bool {
    id.len() == ID_LENGTH && id.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

#[cfg(test)]
mod tests {
    use super::*;
    use volna_core::Providers;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn catalog_uses_its_proxy_without_invoking_audio_transport() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
            time::timeout,
        };
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let route = format!("http://user:secret@{}", proxy.local_addr().unwrap())
            .parse()
            .unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = proxy.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(socket.read_u8().await.unwrap());
            }
            let request = String::from_utf8(request).unwrap().to_ascii_lowercase();
            assert!(request.starts_with("connect api.spotify.com:443 http/1.1"));
            assert!(request.contains("proxy-authorization: basic "));
            socket
                .write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n")
                .await
                .unwrap();
        });
        let provider =
            Spotify::with_playback_and_transport(&route, Providers::default(), |_, _, _| {
                panic!("catalog must not use audio lookup")
            })
            .unwrap();
        let url = Url::parse("https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT").unwrap();
        assert!(
            timeout(
                Duration::from_secs(3),
                provider.metadata(
                    &url,
                    Some(&HeaderValue::from_static("Bearer fixture-token")),
                )
            )
            .await
            .unwrap()
            .is_err()
        );
        timeout(Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap();
    }

    #[test]
    fn validates_spotify_ids_consistently_for_tracks_and_playlists() {
        for (id, valid) in [
            ("4cOdK2wGLETKBW3PvgPWqT", true),
            ("4cOdK2wGLETKBW3PvgPWq", false),
            ("4cOdK2wGLETKBW3PvgPWqTT", false),
            ("4cOdK2wGLETKBW3PvgPWq_", false),
        ] {
            assert_eq!(valid_id(id), valid, "{id}");
            for kind in ["track", "playlist"] {
                let url = Url::parse(&format!("https://open.spotify.com/{kind}/{id}")).unwrap();
                assert_eq!(item_id(&url, kind).is_ok(), valid, "{url}");
            }
        }
    }

    #[test]
    fn caches_the_same_track_for_share_localized_and_embed_links() {
        let mut providers = Providers::default();
        providers.register(Spotify::new(|_, _, _| {
            Box::pin(async { Err(ResolveError::NotImplemented) })
        }));
        let headers = http::HeaderMap::new();
        let id = "4cOdK2wGLETKBW3PvgPWqT";
        let canonical = format!("https://open.spotify.com/track/{id}");
        for variant in ["track", "intl-de/track", "embed/track"] {
            let url = format!("https://open.spotify.com/{variant}/{id}?si=share");
            let identity = providers
                .metadata_identity(&url, &headers)
                .expect("identity");
            assert_eq!(identity.url(), canonical);
        }
        let url = format!("https://open.spotify.com/playlist/{id}");
        assert!(providers.metadata_identity(&url, &headers).is_err());
    }
}
