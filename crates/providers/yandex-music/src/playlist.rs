//! Request-scoped catalog playlist lookup.

use http::HeaderValue;
use serde::Deserialize;
use url::Url;
use volna_core::{Metadata, ResolveError};

use super::{YandexMusic, authorization, error::Failure, track::Track, upstream};

const PLAYLIST_BODY_LIMIT: usize = 8 * 1024 * 1024;

enum PlaylistRef<'a> {
    OwnerKind { user: &'a str, kind: &'a str },
    Uuid(&'a str),
}

impl YandexMusic {
    pub(super) async fn resolve_playlist(
        &self,
        url: &Url,
        credential: Option<&HeaderValue>,
    ) -> Result<Option<Vec<Metadata>>, ResolveError> {
        let Some(playlist) = playlist_path(url)? else {
            return Ok(None);
        };
        let authorization = authorization(credential)?;
        let result = async {
            let mut endpoint = self.base.clone();
            endpoint.set_query(None);
            endpoint.set_fragment(None);
            {
                let mut segments = endpoint
                    .path_segments_mut()
                    .map_err(|_| Failure::BadResponse)?;
                segments.clear();
                match playlist {
                    PlaylistRef::OwnerKind { user, kind } => {
                        segments.extend(["users", user, "playlists", kind]);
                    }
                    PlaylistRef::Uuid(uuid) => {
                        segments.extend(["playlist", uuid]);
                    }
                }
            }
            let response =
                upstream::with_catalog_headers(self.catalog.get(endpoint), authorization)
                    .send()
                    .await
                    .map_err(upstream::redacted_transport_failure)?;
            if !response.status().is_success() {
                return Err(upstream::status_failure(response.status()));
            }
            let bytes = upstream::read_limited(
                response,
                PLAYLIST_BODY_LIMIT,
                upstream::redacted_transport_failure,
            )
            .await?;
            parse(&bytes)
        }
        .await;
        result.map(Some).map_err(Failure::into_resolve)
    }
}

fn playlist_path(url: &Url) -> Result<Option<PlaylistRef<'_>>, ResolveError> {
    let segments: Vec<_> = url.path().trim_end_matches('/').split('/').collect();
    match segments.as_slice() {
        ["", "users", user, "playlists", kind]
            if !user.is_empty()
                && !kind.is_empty()
                && kind.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            Ok(Some(PlaylistRef::OwnerKind { user, kind }))
        }
        ["", "playlists" | "playlist", uuid] if is_playlist_uuid(uuid) => {
            Ok(Some(PlaylistRef::Uuid(uuid)))
        }
        _ if segments.contains(&"playlists") || segments.contains(&"playlist") => {
            Err(ResolveError::UnsupportedPath("yandex_unsupported_path"))
        }
        _ => Ok(None),
    }
}

fn is_playlist_uuid(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

#[derive(Deserialize)]
struct Envelope {
    result: Playlist,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Playlist {
    track_count: usize,
    tracks: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    track: Option<Track>,
}

fn parse(bytes: &[u8]) -> Result<Vec<Metadata>, Failure> {
    let envelope: Envelope = serde_json::from_slice(bytes).map_err(|_| Failure::BadResponse)?;
    if envelope.result.track_count != envelope.result.tracks.len() {
        return Err(Failure::BadResponse);
    }
    envelope
        .result
        .tracks
        .into_iter()
        .filter_map(|entry| entry.track)
        .map(Track::into_metadata)
        .collect()
}

#[cfg(test)]
mod tests {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    use volna_core::Provider;

    use super::*;

    #[test]
    fn reads_ordered_tracks_and_rejects_truncated_catalogs() {
        let tracks = parse(br#"{"result":{"trackCount":3,"tracks":[{"track":{"id":"2","title":"Second","durationMs":1200}},{"track":null},{"track":{"id":1,"title":"First"}}]}}"#).unwrap();
        assert_eq!(
            tracks
                .iter()
                .map(|track| track.id.as_str())
                .collect::<Vec<_>>(),
            ["2", "1"]
        );
        assert_eq!(tracks[0].duration_ms, Some(1200));
        assert!(parse(br#"{"result":{"trackCount":2,"tracks":[]}}"#).is_err());
        assert!(
            parse(br#"{"result":{"trackCount":0,"tracks":[]}}"#)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn matches_owner_kind_and_uuid_playlist_links() {
        for input in [
            "https://music.yandex.ru/users/listener/playlists/42",
            "https://music.yandex.com/playlists/lk.abc-def",
            "https://music.yandex.ru/playlist/lk.abc-def/",
        ] {
            assert!(
                playlist_path(&Url::parse(input).unwrap())
                    .unwrap()
                    .is_some(),
                "{input}"
            );
        }
        for input in [
            "https://music.yandex.ru/album/10",
            "https://music.yandex.ru/track/20",
        ] {
            assert!(
                playlist_path(&Url::parse(input).unwrap())
                    .unwrap()
                    .is_none(),
                "{input}"
            );
        }
        for input in [
            "https://music.yandex.ru/users/u/playlists/not-a-number",
            "https://music.yandex.ru/playlists/",
            "https://music.yandex.ru/playlists/lk.abc-def/extra",
            "https://music.yandex.ru/playlist/bad%20uuid",
        ] {
            assert!(
                playlist_path(&Url::parse(input).unwrap()).is_err(),
                "{input}"
            );
        }
    }

    #[tokio::test]
    async fn playlist_requires_a_request_token() {
        let provider = YandexMusic::new();
        for input in [
            "https://music.yandex.ru/users/listener/playlists/42",
            "https://music.yandex.ru/playlists/lk.abc-def",
        ] {
            let url = Url::parse(input).unwrap();
            assert!(
                matches!(
                    provider.resolve_playlist(&url, None).await,
                    Err(ResolveError::CredentialsRequired("yandex_token_required"))
                ),
                "{input}"
            );
        }
    }

    #[tokio::test]
    async fn uuid_playlist_lookup_uses_the_catalog_uuid_route() {
        let (base, recorded) = serve(
            200,
            r#"{"result":{"trackCount":2,"tracks":[{"track":{"id":"2","title":"Second"}},{"track":null}]}}"#,
        )
        .await;
        let provider = YandexMusic::with_base(base);
        let url = Url::parse("https://music.yandex.ru/playlists/lk.abc-def").unwrap();
        let header = HeaderValue::from_static("secret-token");
        let tracks = provider
            .playlist(&url, Some(&header))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(tracks[0].id, "2");
        assert_eq!(tracks.len(), 1);
        let raw = recorded.await.unwrap();
        let (request_line, rest) = raw.split_once("\r\n").unwrap();
        assert_eq!(request_line, "GET /playlist/lk.abc-def HTTP/1.1");
        assert!(!request_line.contains("secret-token"));
        assert!(
            rest.to_ascii_lowercase()
                .contains("authorization: oauth secret-token")
        );
    }

    #[tokio::test]
    async fn empty_uuid_playlists_return_an_empty_collection() {
        let (base, recorded) = serve(200, r#"{"result":{"trackCount":0,"tracks":[]}}"#).await;
        let provider = YandexMusic::with_base(base);
        let url = Url::parse("https://music.yandex.ru/playlist/lk.abc-def").unwrap();
        let header = HeaderValue::from_static("secret-token");
        let tracks = provider
            .playlist(&url, Some(&header))
            .await
            .unwrap()
            .unwrap();
        assert!(tracks.is_empty());
        recorded.await.unwrap();
    }

    #[tokio::test]
    async fn unknown_uuid_playlists_are_missing() {
        let (base, recorded) = serve(404, r#"{"error":"not found"}"#).await;
        let provider = YandexMusic::with_base(base);
        let url = Url::parse("https://music.yandex.ru/playlists/lk.missing").unwrap();
        let header = HeaderValue::from_static("secret-token");
        let err = provider.playlist(&url, Some(&header)).await.unwrap_err();
        assert!(matches!(err, ResolveError::NotFound("yandex_not_found")));
        recorded.await.unwrap();
    }

    async fn serve(status: u16, body: &str) -> (Url, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
        let address = listener.local_addr().expect("address");
        let body = body.to_owned();
        let recorded = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut buf = Vec::new();
            let mut tmp = [0u8; 2048];
            let raw = loop {
                if buf.windows(4).any(|window| window == b"\r\n\r\n") {
                    break String::from_utf8(buf).expect("http request is ascii");
                }
                let read = socket.read(&mut tmp).await.expect("read");
                if read == 0 {
                    break String::from_utf8(buf).expect("http request is ascii");
                }
                buf.extend_from_slice(&tmp[..read]);
            };
            let reason = match status {
                200 => "OK",
                404 => "Not Found",
                _ => "Error",
            };
            let response = format!(
                "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            socket
                .write_all(response.as_bytes())
                .await
                .expect("write response");
            let _ = socket.shutdown().await;
            raw
        });
        let base = Url::parse(&format!("http://{address}")).expect("mock origin");
        (base, recorded)
    }
}
