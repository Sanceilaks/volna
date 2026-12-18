//! Local Web API fixtures: no Spotify service or real credentials are used.

use std::time::Duration;

use http::{HeaderMap, HeaderValue};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    task::JoinHandle,
    time::timeout,
};
use url::Url;
use volna_core::{AudioFormat, Provider, Providers, ResolveError, SearchQuery};

use crate::Spotify;

const ID: &str = "4cOdK2wGLETKBW3PvgPWqT";
const TOKEN: &str = "fixture-token";

fn track() -> Value {
    json!({"id": ID, "type": "track", "name": "Song", "artists": [{"name": "Artist"}, {"name": "Guest"}], "duration_ms": 123000,
        "album": {"images": [{"url": "https://i.scdn.co/image/cover", "width": 300}]}})
}

fn flagged_track(field: &str, value: bool) -> Value {
    let mut row = track();
    row[field] = json!(value);
    row
}

fn page(items: Vec<Value>, total: usize, offset: usize, more: bool) -> Value {
    json!({"items": items, "total": total, "offset": offset,
        "next": more.then_some("https://wrong.invalid/steal-token")})
}

struct Reply {
    path: String,
    token: &'static str,
    status: u16,
    body: String,
    length: Option<usize>,
}

fn reply(path: &str, body: Value) -> Reply {
    Reply {
        path: path.into(),
        token: TOKEN,
        status: 200,
        body: body.to_string(),
        length: None,
    }
}

async fn fixture(replies: Vec<Reply>) -> (Spotify, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}/v1/", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        for reply in replies {
            let (mut socket, _) = timeout(Duration::from_secs(3), listener.accept())
                .await
                .unwrap()
                .unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(
                    timeout(Duration::from_secs(3), socket.read_u8())
                        .await
                        .unwrap()
                        .unwrap(),
                );
            }
            let request = String::from_utf8(request).unwrap();
            let target = request.split_whitespace().nth(1).unwrap();
            let url = Url::parse(&format!("http://fixture{target}")).unwrap();
            assert_eq!(url.path(), reply.path);
            let lower = request.to_ascii_lowercase();
            assert!(lower.contains(&format!("authorization: bearer {}\r\n", reply.token)));
            assert!(!lower.contains("x-yandex-music-token"));
            assert!(!lower.contains("yandex-secret"));
            assert!(!target.contains(reply.token));
            assert!(!lower.contains("basic "));
            if url.path() == "/v1/search" {
                let pairs: std::collections::HashMap<_, _> = url.query_pairs().collect();
                assert_eq!(pairs["q"], "Музыка & music");
                assert_eq!(pairs["type"], "track");
                assert_eq!(pairs["limit"], "2");
                assert_eq!(pairs["offset"], "0");
            }
            if url.path().ends_with("/tracks") || url.path().ends_with("/items") {
                let pairs: std::collections::HashMap<_, _> = url.query_pairs().collect();
                assert_eq!(pairs["offset"], "1");
                assert_eq!(pairs["limit"], "50");
            }
            let response = format!(
                "HTTP/1.1 {} Fixture\r\nContent-Type: application/json\r\nLocation: https://wrong.invalid/redirect\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                reply.status,
                reply.length.unwrap_or(reply.body.len()),
                reply.body
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    });
    let mut spotify = Spotify::new(|_, _, _| panic!("metadata operations must not open audio"));
    spotify.api_base = Url::parse(&origin).unwrap();
    (spotify, server)
}

fn url(kind: &str) -> Url {
    Url::parse(&format!("https://open.spotify.com/{kind}/{ID}")).unwrap()
}

fn token() -> HeaderValue {
    HeaderValue::from_static("Bearer fixture-token")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_catalog_operation_uses_the_same_api_and_request_token() {
    let album_row = {
        let mut row = track();
        row.as_object_mut().unwrap().remove("album");
        row
    };
    let search = json!({"tracks": {"items": [track(), flagged_track("is_local", true)]}});
    let playlist_row = json!({"item": track(), "track": track()});
    let (mut spotify, server) = fixture(vec![
        reply(&format!("/v1/tracks/{ID}"), track()),
        reply("/v1/search", search),
        reply(&format!("/v1/playlists/{ID}"), json!({"id": ID, "items": page(vec![playlist_row.clone()], 2, 0, true), "tracks": page(vec![], 0, 0, false)})),
        reply(&format!("/v1/playlists/{ID}/items"), page(vec![playlist_row], 2, 1, false)),
        reply(&format!("/v1/albums/{ID}"), json!({"id": ID, "name": "Album", "total_tracks": 2, "images": [{"url": "https://i.scdn.co/image/album", "width": 640}], "tracks": page(vec![album_row.clone()], 2, 0, true)})),
        reply(&format!("/v1/albums/{ID}/tracks"), page(vec![album_row], 2, 1, false)),
        reply(&format!("/v1/tracks/{ID}"), track()),
    ]).await;
    spotify.open_match = Box::new(|metadata, artist, format| {
        assert_eq!(metadata.id, ID);
        assert_eq!(artist.as_deref(), Some("Artist"));
        assert_eq!(format, AudioFormat::Original);
        Box::pin(async { Err(ResolveError::NotFound("fixture_audio_match")) })
    });
    let header = token();
    assert_eq!(
        spotify
            .metadata(&url("track"), Some(&header))
            .await
            .unwrap()
            .artist
            .as_deref(),
        Some("Artist, Guest")
    );
    let mut providers = Providers::default();
    providers.register(spotify);
    let mut headers = HeaderMap::new();
    headers.insert("X-Spotify-Token", header);
    headers.insert(
        "X-Yandex-Music-Token",
        HeaderValue::from_static("yandex-secret"),
    );
    let results = providers
        .search(
            "spotify",
            &SearchQuery::new("Музыка & music", 2).unwrap(),
            &headers,
        )
        .await
        .unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].url, url("track").as_str());
    assert_eq!(
        results[0].metadata.artwork_url.as_deref(),
        Some("https://i.scdn.co/image/cover")
    );
    let playlist = providers
        .playlist(url("playlist").as_str(), &headers)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(playlist.len(), 2);
    assert_eq!(playlist[0].id, playlist[1].id);
    let album = providers
        .album(url("album").as_str(), &headers)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(album.name, "Album");
    assert_eq!(album.tracks.len(), 2);
    assert_eq!(
        album.tracks[0].metadata.artwork_url.as_deref(),
        Some("https://i.scdn.co/image/album")
    );
    assert_eq!(
        providers
            .open_audio(url("track").as_str(), &headers)
            .await
            .err()
            .unwrap()
            .code(),
        "fixture_audio_match"
    );
    server.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn all_operations_require_valid_request_credentials_before_io() {
    let spotify = Spotify::new(|_, _, _| panic!("invalid credentials must not open audio"));
    let query = SearchQuery::new("music", 2).unwrap();
    let opaque = HeaderValue::from_bytes(b"opaque-\xff").unwrap();
    let whitespace = HeaderValue::from_static("Bearer ");
    let malformed = HeaderValue::from_static("fixture-token");
    for (header, expected) in [
        (None, "spotify_token_required"),
        (Some(&whitespace), "spotify_token_required"),
        (Some(&opaque), "invalid_spotify_token_header"),
        (Some(&malformed), "invalid_spotify_token_header"),
    ] {
        assert_eq!(
            spotify.search(&query, header).await.unwrap_err().code(),
            expected
        );
        assert_eq!(
            spotify
                .metadata(&url("track"), header)
                .await
                .unwrap_err()
                .code(),
            expected
        );
        assert_eq!(
            spotify
                .playlist(&url("playlist"), header)
                .await
                .unwrap_err()
                .code(),
            expected
        );
        assert_eq!(
            spotify
                .album(&url("album"), header)
                .await
                .unwrap_err()
                .code(),
            expected
        );
        assert_eq!(
            spotify
                .open_audio(&url("track"), header)
                .await
                .err()
                .unwrap()
                .code(),
            expected
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn upstream_errors_redirects_and_oversized_responses_are_bounded() {
    for (status, body, length, expected) in [
        (401, "{}", None, "invalid_spotify_token"),
        (403, "{}", None, "spotify_access_denied"),
        (404, "{}", None, "spotify_not_found"),
        (429, "{}", None, "spotify_unavailable"),
        (302, "{}", None, "spotify_unavailable"),
        (200, "not-json", None, "spotify_bad_response"),
        (200, "{}", Some(2 * 1024 * 1024 + 1), "spotify_bad_response"),
    ] {
        let mut response = reply(&format!("/v1/tracks/{ID}"), json!({}));
        response.status = status;
        response.body = body.into();
        response.length = length;
        let (spotify, server) = fixture(vec![response]).await;
        assert_eq!(
            spotify
                .metadata(&url("track"), Some(&token()))
                .await
                .unwrap_err()
                .code(),
            expected,
            "status={status}"
        );
        server.await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn playlists_skip_unavailable_local_and_episode_entries_and_read_legacy_fields() {
    let items = vec![
        json!({"track": track()}),
        json!({"track": null}),
        json!({"item": {"type": "episode"}}),
        json!({"is_local": true, "item": {}}),
        json!({"item": flagged_track("is_playable", false)}),
    ];
    let (spotify, server) = fixture(vec![reply(
        &format!("/v1/playlists/{ID}"),
        json!({"id": ID, "tracks": page(items, 5, 0, false)}),
    )])
    .await;
    assert_eq!(
        spotify
            .playlist(&url("playlist"), Some(&token()))
            .await
            .unwrap()
            .unwrap()
            .len(),
        1
    );
    server.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn incomplete_collections_fail_instead_of_returning_partial_success() {
    for tracks in [
        page(vec![], 1, 0, true),
        page(vec![track()], 2, 0, false),
        page(vec![], 10_001, 0, true),
        page(vec![track()], 1, 1, false),
    ] {
        let (spotify, server) = fixture(vec![reply(&format!("/v1/albums/{ID}"), json!({"id": ID, "name": "Album", "total_tracks": tracks["total"], "images": [], "tracks": tracks}))]).await;
        assert_eq!(
            spotify
                .album(&url("album"), Some(&token()))
                .await
                .unwrap_err()
                .code(),
            "spotify_album_incomplete"
        );
        server.await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reused_adapter_uses_each_requests_token() {
    let mut second = reply(&format!("/v1/tracks/{ID}"), track());
    second.token = "another-token";
    let (spotify, server) =
        fixture(vec![reply(&format!("/v1/tracks/{ID}"), track()), second]).await;
    spotify
        .metadata(&url("track"), Some(&token()))
        .await
        .unwrap();
    spotify
        .metadata(
            &url("track"),
            Some(&HeaderValue::from_static("Bearer another-token")),
        )
        .await
        .unwrap();
    server.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn empty_and_malformed_searches_are_distinct() {
    for (body, expected) in [
        (json!({"tracks": {"items": []}}), None),
        (json!({}), Some("spotify_bad_response")),
        (
            json!({"tracks": {"items": [{"id": "bad", "type": "track", "name": "Song"}]}}),
            Some("spotify_bad_response"),
        ),
    ] {
        let (spotify, server) = fixture(vec![reply("/v1/search", body)]).await;
        let query = SearchQuery::new("Музыка & music", 2).unwrap();
        let result = spotify.search(&query, Some(&token())).await;
        if let Some(expected) = expected {
            assert_eq!(result.unwrap_err().code(), expected);
        } else {
            assert!(result.unwrap().is_empty());
        }
        server.await.unwrap();
    }
}

#[test]
fn cache_identity_and_authorization_keep_tokens_scoped_and_redacted() {
    let mut providers = Providers::default();
    providers.register(Spotify::new(|_, _, _| panic!("no audio")));
    let mut headers = HeaderMap::new();
    headers.insert("X-Yandex-Music-Token", token());
    let without = providers
        .metadata_identity(url("track").as_str(), &headers)
        .unwrap();
    assert!(without.credential().is_none());
    headers.insert("X-Spotify-Token", token());
    let with = providers
        .metadata_identity(url("track").as_str(), &headers)
        .unwrap();
    assert_eq!(with.credential(), Some(b"Bearer fixture-token".as_slice()));
    assert!(!with.url().contains(TOKEN));
    let auth = crate::api::authorization(Some(&token())).unwrap();
    assert!(auth.is_sensitive());
    assert!(!format!("{auth:?}").contains(TOKEN));
}
