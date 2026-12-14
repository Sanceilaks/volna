# Volna

Volna is a Rust HTTP service for audio streaming, media metadata, and downloads. It exposes a native API, Lavalink v4 track lookup and decoding, and ydls-compatible audio download URLs.

## Run locally

```sh
cargo run --locked -p volna-server
curl -f http://127.0.0.1:8080/healthz
```

Set `VOLNA_BIND` to change the listen address. The local binary defaults to `127.0.0.1:8080`, and the container defaults to `0.0.0.0:8080`.

Set `VOLNA_REDIS_URL` to remember successful metadata lookups. Volna stores them only when Redis answers at startup. Each entry lives for `VOLNA_METADATA_TTL_SECS` seconds, which defaults to 600. `0` leaves Redis unused. The Redis key is a hash of the track scheme, host, path, and caller credential, so the credential itself is not stored. Query strings are not part of the hash. Audio is not stored: a Yandex or SoundCloud file URL is created for that download and is not reused. If Redis is unset or does not answer, each metadata lookup is read from the source.

The default log level is `info`. Each request logs the method, path, source URL, and status. Set `RUST_LOG` to change the filter. The HTTP binary target is `volna`. Provider crates use underscores: `RUST_LOG=info,volna=debug,volna_soundcloud=debug,volna_yandex_music=debug`. In Docker, pass it with `-e 'RUST_LOG=warn'`.

### Docker

```sh
docker build -t volna:local .
docker run --rm -p 127.0.0.1:8080:8080 volna:local
```

Publishing a GitHub Release builds the image for `linux/amd64` and `linux/arm64`. Each image gets the release tag. Stable releases also get `latest`. To enable anonymous pulls, set the GHCR package visibility to Public after the first publish.

Replace `OWNER` and `REPO` with the lowercase GitHub owner and repository names.

```sh
docker pull ghcr.io/OWNER/REPO:latest
docker run --rm -p 127.0.0.1:8080:8080 ghcr.io/OWNER/REPO:latest
```

## HTTP API

| Route | Current behavior |
| --- | --- |
| `GET /healthz` | Returns `200 OK` when the process can handle requests |
| `GET /version` | Returns the Volna version as plain text |
| `GET /api/v1/metadata?url=…` | Selects a provider. A Yandex Music or SoundCloud track link returns metadata |
| `GET /api/v1/stream?url=…` | Streams a Yandex Music or SoundCloud track |
| `GET /v4/loadtracks?identifier=…` | Loads a single track by source URL with Lavalink v4 track, empty, or error results |
| `GET /v4/decodetrack`, `POST /v4/decodetracks` | Decode Lavalink track metadata for one or more encoded tracks |
| `GET /v4/websocket` | Returns `501`. Discord voice playback and player sessions are pending |
| `GET /?url=…`, `GET /<URL>`, `GET /<format>/<URL>` | Download audio through the provider stream using ydls request forms |

For Yandex Music, send the listener's token in the `X-Yandex-Music-Token` header. Volna forwards that token only to `api.music.yandex.net`, and only for the current request. The storage host that serves the audio does not receive it. These links name one track:

- `https://music.yandex.ru/album/<album>/track/<track>`
- `https://music.yandex.com/album/<album>/track/<track>`
- `https://music.yandex.ru/track/<track>`
- `https://music.yandex.com/track/<track>`

Missing or blank tokens return `401` with `yandex_token_required`. A malformed token header returns `400` with `invalid_yandex_token_header`. A token the source rejects returns `401` with `invalid_yandex_token`. A Yandex Music URL that is not a track returns `400` with `yandex_unsupported_path`. An unknown track returns `404` with `yandex_not_found`. If the source cannot be reached, the response is `502` with `yandex_unavailable`. If the payload cannot be read, the response is `502` with `yandex_bad_response`.

SoundCloud tracks do not use a listener token. Volna reads a public website client id and sends it only to `api-v2.soundcloud.com` for the current lookup. These links name one track:

- `https://soundcloud.com/<user>/<track>`
- `https://www.soundcloud.com/<user>/<track>`
- `https://m.soundcloud.com/<user>/<track>`
- `https://soundcloud.com/<user>/<track>/<secret>`
- `https://on.soundcloud.com/<code>` when the short link is one track
- `https://api.soundcloud.com/tracks/<id>`
- `https://api-v2.soundcloud.com/tracks/<id>`
- `https://w.soundcloud.com/player/?url=<track url>`

A profile, set, station, or other listing returns `400` with `soundcloud_unsupported_path`. An unknown track returns `404` with `soundcloud_not_found`. If the source cannot be reached, the response is `502` with `soundcloud_unavailable`. If the payload cannot be read, the response is `502` with `soundcloud_bad_response`. For a SoundCloud track, `source` is `soundcloud`. The artist is the publisher credit when SoundCloud provides one, otherwise the uploader name.

The metadata body includes `id`, `source`, `title`, `artist`, `duration_ms`, and `artwork_url`. For a Yandex track, `source` is `yandex-music`. Missing optional fields serialize as `null`.

### Audio streaming

A successful stream response sends the provider's encoded bytes with its `Content-Type` and an exact `Content-Length` when available. The response body pulls chunks as the transport can send them. A read failure after headers have been sent interrupts the transfer, while a failure to open the stream produces a JSON HTTP error.

This endpoint streams from the beginning of the source. Byte-range seeking, transcoding, and Discord voice playback are future work.

### Compatibility

The Lavalink track endpoints accept individual source URLs. Search, playlists, session management, and Discord voice are outside the current implementation.

The ydls download routes serve the source audio as provided. For example, `/?url=…&format=mp3` and `/mp3/https://…` request an MP3 download. Explicit `mp3` and `flac` formats work when the source already provides that representation. Format conversion and options such as `codec`, `time`, `items`, and `retranscode` return `501`. A Yandex Music or SoundCloud download returns the source audio. SoundCloud prefers one complete file when the source offers it. Otherwise it reads the HLS playlist and streams the initialization section and media segments in order. That representation is often `audio/mp4`, so an explicit `mp3` download succeeds only when the source file itself is `audio/mpeg`.

## Workspace

| Crate | Responsibility |
| --- | --- |
| `volna-server` | Axum, routing, and HTTP contracts |
| `volna-core` | Domain model, provider contract, and provider registry |
| `volna-yandex-music` | Yandex Music track adapter |
| `volna-soundcloud` | SoundCloud track adapter |

[Contributing](CONTRIBUTING.md) · [WTFPL v2](LICENSE)
