//! Request-scoped Spotify Web API transport and catalog types.

use http::HeaderValue;
use reqwest::StatusCode;
use serde::{Deserialize, de::DeserializeOwned};
use url::Url;
use volna_core::{Metadata, ResolveError, SearchTrack};

use super::{BAD_RESPONSE, NOT_FOUND, Spotify, UNAVAILABLE, valid_id};

pub(super) const API_ORIGIN: &str = "https://api.spotify.com/v1/";
const BODY_LIMIT: usize = 2 * 1024 * 1024;

pub(super) struct CatalogTrack {
    pub metadata: Metadata,
    pub primary_artist: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct Track {
    pub id: Option<String>,
    #[serde(rename = "type")]
    kind: String,
    name: String,
    #[serde(default)]
    artists: Vec<Artist>,
    duration_ms: Option<u64>,
    album: Option<AlbumArt>,
    is_local: Option<bool>,
    is_playable: Option<bool>,
}

#[derive(Deserialize)]
struct Artist {
    name: String,
}

#[derive(Deserialize)]
struct AlbumArt {
    images: Vec<Image>,
}

#[derive(Deserialize)]
pub(super) struct Image {
    url: String,
    width: Option<u32>,
}

impl Spotify {
    pub(super) async fn get<T: DeserializeOwned>(
        &self,
        path: &str,
        parameters: &[(&str, String)],
        credential: Option<&HeaderValue>,
    ) -> Result<T, ResolveError> {
        let authorization = authorization(credential)?;
        // Paths are constructed from validated IDs. No upstream URL is followed.
        let mut endpoint = self.api_base.join(path).map_err(|_| BAD_RESPONSE)?;
        endpoint
            .query_pairs_mut()
            .extend_pairs(parameters.iter().map(|(key, value)| (*key, value.as_str())));
        let mut response = self
            .http
            .get(endpoint)
            .header(http::header::AUTHORIZATION, authorization)
            .send()
            .await
            .map_err(|error| {
                log::warn!(
                    "spotify.catalog.failed reason={}",
                    volna_core::transport_failure_reason(&error)
                );
                UNAVAILABLE
            })?;
        match response.status() {
            StatusCode::OK => {}
            StatusCode::UNAUTHORIZED => {
                return Err(ResolveError::RejectedCredentials("invalid_spotify_token"));
            }
            StatusCode::FORBIDDEN => {
                return Err(ResolveError::RejectedCredentials("spotify_access_denied"));
            }
            StatusCode::NOT_FOUND | StatusCode::GONE => return Err(NOT_FOUND),
            _ => return Err(UNAVAILABLE),
        }
        if response
            .content_length()
            .is_some_and(|length| length > BODY_LIMIT as u64)
        {
            return Err(BAD_RESPONSE);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| UNAVAILABLE)? {
            if chunk.len() > BODY_LIMIT - bytes.len() {
                return Err(BAD_RESPONSE);
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| BAD_RESPONSE)
    }

    pub(super) async fn lookup(
        &self,
        id: &str,
        credential: Option<&HeaderValue>,
    ) -> Result<CatalogTrack, ResolveError> {
        let track: Track = self.get(&format!("tracks/{id}"), &[], credential).await?;
        if track.id.as_deref() != Some(id) {
            return Err(BAD_RESPONSE);
        }
        track.into_catalog(&[])?.ok_or(NOT_FOUND)
    }
}

pub(super) fn authorization(credential: Option<&HeaderValue>) -> Result<HeaderValue, ResolveError> {
    let raw = credential
        .ok_or(ResolveError::CredentialsRequired("spotify_token_required"))?
        .to_str()
        .map_err(|_| ResolveError::InvalidCredentials("invalid_spotify_token_header"))?;
    let token = raw
        .strip_prefix("Bearer ")
        .ok_or(ResolveError::InvalidCredentials(
            "invalid_spotify_token_header",
        ))?;
    if token.is_empty() {
        return Err(ResolveError::CredentialsRequired("spotify_token_required"));
    }
    // OAuth bearer tokens contain no whitespace or control characters.
    if !token
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"-._~+/=".contains(&byte))
    {
        return Err(ResolveError::InvalidCredentials(
            "invalid_spotify_token_header",
        ));
    }
    let mut value = HeaderValue::from_str(raw)
        .map_err(|_| ResolveError::InvalidCredentials("invalid_spotify_token_header"))?;
    value.set_sensitive(true);
    Ok(value)
}

impl Track {
    pub(super) fn into_catalog(
        self,
        inherited_images: &[Image],
    ) -> Result<Option<CatalogTrack>, ResolveError> {
        if self.kind != "track" || self.is_local == Some(true) || self.is_playable == Some(false) {
            return Ok(None);
        }
        let id = self.id.filter(|id| valid_id(id)).ok_or(BAD_RESPONSE)?;
        let title = self.name.trim();
        if title.is_empty() {
            return Err(BAD_RESPONSE);
        }
        let artists: Vec<_> = self
            .artists
            .iter()
            .map(|artist| artist.name.trim())
            .filter(|artist| !artist.is_empty())
            .collect();
        let images = self
            .album
            .as_ref()
            .map_or(inherited_images, |album| &album.images);
        let artwork_url = images
            .iter()
            .filter(|image| valid_artwork(&image.url))
            .max_by_key(|image| image.width)
            .map(|image| image.url.clone());
        Ok(Some(CatalogTrack {
            primary_artist: artists.first().map(|artist| (*artist).to_owned()),
            metadata: Metadata {
                id,
                source: "spotify",
                title: title.to_owned(),
                artist: (!artists.is_empty()).then(|| artists.join(", ")),
                duration_ms: self.duration_ms.filter(|duration| *duration != 0),
                artwork_url,
            },
        }))
    }
}

pub(super) fn search_track(metadata: Metadata) -> SearchTrack {
    SearchTrack {
        url: format!("https://open.spotify.com/track/{}", metadata.id),
        metadata,
    }
}

fn valid_artwork(raw: &str) -> bool {
    Url::parse(raw).is_ok_and(|url| {
        url.scheme() == "https"
            && url.username().is_empty()
            && url.password().is_none()
            && url.port().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && url
                .host_str()
                .is_some_and(|host| host == "i.scdn.co" || host.ends_with(".spotifycdn.com"))
    })
}
