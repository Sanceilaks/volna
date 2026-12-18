//! Yandex Music adapter for Volna.
//!
//! A caller passes a track or playlist link and a token for that request. The
//! adapter asks the catalog for metadata and can open individual track audio.
//! The token is sent only to the catalog.

mod audio;
mod discovery;
mod error;
mod link;
mod playlist;
mod token;
mod track;
mod upstream;

use http::HeaderValue;
use url::Url;
use volna_core::{AudioStream, MetadataFuture, OpenAudioFuture, Provider, ResolveError};

use crate::error::Failure;
use crate::link::TrackLink;
use crate::token::{Token, TokenError};

fn is_music_host(host: &str) -> bool {
    matches!(host, "music.yandex.ru" | "music.yandex.com")
}

/// Yandex Music adapter.
///
/// Both HTTP clients are reused across requests. The token is not stored on this
/// value: each call receives the credential for that request alone, and only the
/// catalog client is allowed to send it.
pub struct YandexMusic {
    catalog: reqwest::Client,
    media: reqwest::Client,
    base: Url,
}

impl std::fmt::Debug for YandexMusic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("YandexMusic").finish_non_exhaustive()
    }
}

impl YandexMusic {
    /// Builds an adapter aimed at `https://api.music.yandex.net`.
    pub fn new() -> Self {
        Self::with_transport(&volna_core::OutboundRoute::default())
            .expect("Yandex Music HTTP clients build")
    }

    /// Builds pooled catalog and media clients using the selected route.
    pub fn with_transport(route: &volna_core::OutboundRoute) -> reqwest::Result<Self> {
        let base = Url::parse("https://api.music.yandex.net").expect("production API URL is valid");
        Self::with_base_and_transport(base, route)
    }

    #[cfg(test)]
    fn with_base(base: Url) -> Self {
        Self::with_base_and_transport(base, &volna_core::OutboundRoute::default())
            .expect("Yandex Music HTTP clients build")
    }

    fn with_base_and_transport(
        base: Url,
        route: &volna_core::OutboundRoute,
    ) -> reqwest::Result<Self> {
        let catalog = upstream::build_client(&base, route)?;
        let media = audio::build_media_client(&base, route)?;
        Ok(Self {
            catalog,
            media,
            base,
        })
    }

    async fn resolve(
        &self,
        url: &Url,
        credential: Option<&HeaderValue>,
    ) -> Result<volna_core::Metadata, ResolveError> {
        // A path that is not a track never reaches the catalog, so it does not need a token.
        let link = TrackLink::parse(url).map_err(Failure::into_resolve)?;
        log::debug!("yandex.music.track.started id={}", link.track_id());
        let authorization = authorization(credential)?;
        let metadata = self
            .fetch_track(authorization, &link)
            .await
            .map_err(Failure::into_resolve)?;
        let duration = metadata
            .duration_ms
            .map(|ms| ms.to_string())
            .unwrap_or_else(|| "-".into());
        log::info!(
            "yandex.music.track.resolved id={} duration_ms={duration} title={}",
            metadata.id,
            metadata.title
        );
        Ok(metadata)
    }

    async fn open(
        &self,
        url: &Url,
        credential: Option<&HeaderValue>,
    ) -> Result<AudioStream, ResolveError> {
        let link = TrackLink::parse(url).map_err(Failure::into_resolve)?;
        log::debug!("yandex.music.audio.started id={}", link.track_id());
        let authorization = authorization(credential)?;
        self.open_track(authorization, &link, volna_core::AudioRequest::default())
            .await
    }
}

fn authorization(credential: Option<&HeaderValue>) -> Result<HeaderValue, ResolveError> {
    let token = Token::from_header(credential).map_err(|err| match err {
        TokenError::Missing => ResolveError::CredentialsRequired("yandex_token_required"),
        TokenError::Malformed => ResolveError::InvalidCredentials("invalid_yandex_token_header"),
    })?;
    token
        .authorization()
        .map_err(|_| ResolveError::InvalidCredentials("invalid_yandex_token_header"))
}

impl Default for YandexMusic {
    fn default() -> Self {
        Self::new()
    }
}

impl Provider for YandexMusic {
    fn open_audio_request<'a>(
        &'a self,
        url: &'a Url,
        credential: Option<&'a HeaderValue>,
        format: volna_core::AudioFormat,
        request: volna_core::AudioRequest,
    ) -> OpenAudioFuture<'a> {
        Box::pin(async move {
            let link = TrackLink::parse(url).map_err(Failure::into_resolve)?;
            let audio = self
                .open_track(authorization(credential)?, &link, request)
                .await?;
            if !format.accepts(audio.content_type()) {
                return Err(ResolveError::AudioFormatUnavailable);
            }
            Ok(audio)
        })
    }

    fn source(&self) -> &'static str {
        "yandex-music"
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
        url.host_str().is_some_and(is_music_host)
    }

    fn credential_header(&self) -> Option<&'static str> {
        Some("x-yandex-music-token")
    }

    fn metadata<'a>(
        &'a self,
        url: &'a Url,
        credential: Option<&'a HeaderValue>,
    ) -> MetadataFuture<'a> {
        Box::pin(self.resolve(url, credential))
    }

    fn open_audio<'a>(
        &'a self,
        url: &'a Url,
        credential: Option<&'a HeaderValue>,
    ) -> OpenAudioFuture<'a> {
        Box::pin(self.open(url, credential))
    }
}

#[cfg(test)]
mod tests {
    use http::HeaderValue;
    use url::Url;
    use volna_core::{Provider, ResolveError};

    use super::YandexMusic;

    #[test]
    fn recognizes_yandex_music_hosts() {
        let provider = YandexMusic::new();
        let cases = [
            ("https://music.yandex.ru/album/1/track/2", true),
            ("https://music.yandex.com/track/2", true),
            ("https://music.yandex.ru.evil/album/1/track/2", false),
            ("https://www.music.yandex.ru/album/1/track/2", false),
            ("https://soundcloud.com/artist/track", false),
        ];
        for (input, expected) in cases {
            let url = Url::parse(input).expect("fixture url");
            assert_eq!(provider.supports(&url), expected, "{input}");
        }
    }

    #[tokio::test]
    async fn missing_token_is_rejected_before_the_catalog() {
        let provider = YandexMusic::new();
        let url = Url::parse("https://music.yandex.ru/album/10/track/20").expect("link");
        let err = provider
            .metadata(&url, None)
            .await
            .expect_err("missing token");
        assert!(matches!(
            err,
            ResolveError::CredentialsRequired("yandex_token_required")
        ));
    }

    #[tokio::test]
    async fn blank_token_is_rejected_before_the_catalog() {
        let provider = YandexMusic::new();
        let url = Url::parse("https://music.yandex.ru/track/20").expect("link");
        let header = HeaderValue::from_static("   ");
        let err = provider
            .metadata(&url, Some(&header))
            .await
            .expect_err("blank token");
        assert!(matches!(
            err,
            ResolveError::CredentialsRequired("yandex_token_required")
        ));
    }

    #[tokio::test]
    async fn opaque_token_header_is_malformed() {
        let provider = YandexMusic::new();
        let url = Url::parse("https://music.yandex.ru/track/20").expect("link");
        let header = HeaderValue::from_bytes(&[0xff]).expect("opaque header");
        let err = provider
            .metadata(&url, Some(&header))
            .await
            .expect_err("opaque token");
        assert!(matches!(
            err,
            ResolveError::InvalidCredentials("invalid_yandex_token_header")
        ));
    }

    #[tokio::test]
    async fn stream_without_a_token_is_rejected_before_the_catalog() {
        let provider = YandexMusic::new();
        let url = Url::parse("https://music.yandex.ru/album/10/track/20").expect("link");
        let err = match provider.open_audio(&url, None).await {
            Ok(_) => panic!("missing token should fail before the catalog"),
            Err(err) => err,
        };
        assert!(matches!(
            err,
            ResolveError::CredentialsRequired("yandex_token_required")
        ));
    }

    #[tokio::test]
    async fn album_page_is_not_a_track() {
        let provider = YandexMusic::new();
        let url = Url::parse("https://music.yandex.ru/album/10").expect("album");
        let err = provider.metadata(&url, None).await.expect_err("album page");
        assert!(matches!(
            err,
            ResolveError::UnsupportedPath("yandex_unsupported_path")
        ));
    }
}
