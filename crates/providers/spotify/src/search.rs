//! Spotify catalog search using an application token, with no listener credentials.

use reqwest::{Response, StatusCode};
use serde::Deserialize;
use url::Url;
use volna_core::{Metadata, ResolveError, SearchQuery, SearchTrack};

use super::{Spotify, valid_id};

const SEARCH_API: &str = "https://api.spotify.com/v1/search";
const TOKEN_API: &str = "https://accounts.spotify.com/api/token";
const SEARCH_LIMIT: usize = 2 * 1024 * 1024;
const AUTH_LIMIT: usize = 16 * 1024;
const SEARCH_UNAVAILABLE: ResolveError = ResolveError::Upstream("spotify_search_unavailable");
const SEARCH_BAD_RESPONSE: ResolveError = ResolveError::Upstream("spotify_search_bad_response");
const SEARCH_NOT_CONFIGURED: ResolveError = ResolveError::Upstream("spotify_search_not_configured");

pub(super) struct SearchClient {
    credentials: Option<(String, String)>,
    api: Url,
    auth: Url,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    expires_in: u64,
    token_type: String,
}

#[derive(Deserialize)]
struct SearchResponse {
    tracks: SearchPage,
}

#[derive(Deserialize)]
struct SearchPage {
    items: Vec<Track>,
}

#[derive(Deserialize)]
struct Track {
    id: String,
    name: String,
    #[serde(default)]
    artists: Vec<Artist>,
    duration_ms: Option<u64>,
    album: Option<Album>,
    is_local: Option<bool>,
    is_playable: Option<bool>,
}

#[derive(Deserialize)]
struct Artist {
    name: String,
}

#[derive(Deserialize)]
struct Album {
    #[serde(default)]
    images: Vec<Image>,
}

#[derive(Deserialize)]
struct Image {
    url: String,
    width: Option<u32>,
}

impl SearchClient {
    pub(super) fn from_env() -> Self {
        let credentials = std::env::var("VOLNA_SPOTIFY_CLIENT_ID")
            .ok()
            .zip(std::env::var("VOLNA_SPOTIFY_CLIENT_SECRET").ok())
            .filter(|(id, secret)| !id.is_empty() && !secret.is_empty());
        Self {
            credentials,
            api: Url::parse(SEARCH_API).expect("constant Spotify search URL"),
            auth: Url::parse(TOKEN_API).expect("constant Spotify token URL"),
        }
    }

    async fn token(&self, spotify: &Spotify) -> Result<String, ResolveError> {
        let (id, secret) = self.credentials.as_ref().ok_or(SEARCH_NOT_CONFIGURED)?;
        let response = spotify
            .http
            .post(self.auth.clone())
            .basic_auth(id, Some(secret))
            .form(&[("grant_type", "client_credentials")])
            .send()
            .await
            .map_err(|_| SEARCH_UNAVAILABLE)?;
        if response.status() != StatusCode::OK {
            return Err(SEARCH_UNAVAILABLE);
        }
        let body = read_limited(response, AUTH_LIMIT).await?;
        let token: TokenResponse =
            serde_json::from_slice(&body).map_err(|_| SEARCH_BAD_RESPONSE)?;
        if token.token_type != "Bearer" || token.access_token.is_empty() || token.expires_in == 0 {
            return Err(SEARCH_BAD_RESPONSE);
        }
        Ok(token.access_token)
    }
}

impl Spotify {
    pub(super) async fn discover(
        &self,
        query: &SearchQuery,
    ) -> Result<Vec<SearchTrack>, ResolveError> {
        let token = self.search.token(self).await?;
        let mut endpoint = self.search.api.clone();
        endpoint
            .query_pairs_mut()
            .append_pair("q", query.query())
            .append_pair("type", "track")
            .append_pair("limit", &query.limit().to_string())
            .append_pair("offset", "0");
        let response = self
            .http
            .get(endpoint)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|_| SEARCH_UNAVAILABLE)?;
        if response.status() != StatusCode::OK {
            return Err(SEARCH_UNAVAILABLE);
        }
        parse(&read_limited(response, SEARCH_LIMIT).await?, query.limit())
    }
}

async fn read_limited(mut response: Response, limit: usize) -> Result<Vec<u8>, ResolveError> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(SEARCH_BAD_RESPONSE);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| SEARCH_UNAVAILABLE)? {
        if chunk.len() > limit - bytes.len() {
            return Err(SEARCH_BAD_RESPONSE);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn parse(body: &[u8], limit: usize) -> Result<Vec<SearchTrack>, ResolveError> {
    let page: SearchResponse = serde_json::from_slice(body).map_err(|_| SEARCH_BAD_RESPONSE)?;
    page.tracks
        .items
        .into_iter()
        .take(limit)
        .filter(|track| track.is_local != Some(true) && track.is_playable != Some(false))
        .map(|track| {
            if !valid_id(&track.id) || track.name.trim().is_empty() {
                return Err(SEARCH_BAD_RESPONSE);
            }
            let artists: Vec<_> = track
                .artists
                .into_iter()
                .map(|artist| artist.name.trim().to_owned())
                .filter(|name| !name.is_empty())
                .collect();
            let artwork_url = track.album.and_then(|album| {
                album
                    .images
                    .into_iter()
                    .filter(|image| super::embed::valid_artwork(&image.url))
                    .max_by_key(|image| image.width)
                    .map(|image| image.url)
            });
            let url = format!("https://open.spotify.com/track/{}", track.id);
            Ok(SearchTrack {
                url,
                metadata: Metadata {
                    id: track.id,
                    source: "spotify",
                    title: track.name.trim().to_owned(),
                    artist: (!artists.is_empty()).then(|| artists.join(", ")),
                    duration_ms: track.duration_ms.filter(|duration| *duration != 0),
                    artwork_url,
                },
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn search_uses_application_token_without_forwarding_credentials() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for path in ["/api/token", "/v1/search"] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = vec![0; 4096];
                let size = socket.read(&mut request).await.unwrap();
                let request = String::from_utf8_lossy(&request[..size]);
                assert!(request.contains(path));
                let body = if path == "/api/token" {
                    assert!(
                        request.contains("authorization: Basic ")
                            || request.contains("Authorization: Basic ")
                    );
                    r#"{"access_token":"app-token","token_type":"Bearer","expires_in":3600}"#
                } else {
                    assert!(request.contains("q=music"));
                    assert!(request.contains("limit=2"));
                    assert!(
                        request.contains("authorization: Bearer app-token")
                            || request.contains("Authorization: Bearer app-token")
                    );
                    assert!(!request.contains("client-secret"));
                    r#"{"tracks":{"items":[{"id":"4cOdK2wGLETKBW3PvgPWqT","name":"Song"}]}}"#
                };
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        let mut spotify = Spotify::new(|_, _, _| panic!("search must not open audio"));
        spotify.search.credentials = Some(("client-id".into(), "client-secret".into()));
        spotify.search.auth = Url::parse(&format!("{origin}/api/token")).unwrap();
        spotify.search.api = Url::parse(&format!("{origin}/v1/search")).unwrap();
        let tracks = spotify
            .discover(&SearchQuery::new("music", 2).unwrap())
            .await
            .unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].metadata.source, "spotify");
        server.await.unwrap();
    }

    #[test]
    fn parses_bounded_tracks_and_skips_unplayable_results() {
        let body = br#"{"tracks":{"items":[{"id":"4cOdK2wGLETKBW3PvgPWqT","name":"Song","artists":[{"name":"Artist"}],"duration_ms":123000,"album":{"images":[{"url":"https://i.scdn.co/image/cover","width":300}]}},{"id":"4cOdK2wGLETKBW3PvgPWqU","name":"Local","is_local":true}]}}"#;
        let tracks = parse(body, 2).unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(
            tracks[0].url,
            "https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT"
        );
        assert_eq!(tracks[0].metadata.artist.as_deref(), Some("Artist"));
        assert_eq!(tracks[0].metadata.duration_ms, Some(123000));
        assert_eq!(
            tracks[0].metadata.artwork_url.as_deref(),
            Some("https://i.scdn.co/image/cover")
        );
        assert!(parse(br#"{}"#, 10).is_err());
        assert!(parse(br#"{"tracks":{"items":[{"id":"bad","name":"Song"}]}}"#, 10).is_err());
    }
}
