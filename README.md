<p align="center">
  <img src="docs/logo.svg#gh-light-mode-only" width="480" alt="Volna">
  <img src="docs/logo-dark.svg#gh-dark-mode-only" width="480" alt="Volna">
</p>

<p align="center">
  A track link in. Metadata, a stream, or a file out.<br>
  Yandex Music and SoundCloud, through one HTTP service.
</p>

<p align="center">
  <a href="https://github.com/Sanceilaks/volna/releases/tag/0.1"><img src="https://img.shields.io/github/v/release/Sanceilaks/volna?label=release" alt="Release 0.1"></a>
  <a href="https://github.com/Sanceilaks/volna/pkgs/container/volna"><img src="https://img.shields.io/badge/ghcr.io-sanceilaks%2Fvolna-2496ED" alt="ghcr.io/sanceilaks/volna"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-WTFPL-lightgrey" alt="WTFPL"></a>
</p>

<p align="center">
  <a href="#start">Start</a>
  &nbsp;·&nbsp;
  <a href="#use-it">Use it</a>
  &nbsp;·&nbsp;
  <a href="#track-links">Track links</a>
  &nbsp;·&nbsp;
  <a href="#how-a-request-moves">How a request moves</a>
  &nbsp;·&nbsp;
  <a href="#configuration">Configuration</a>
</p>

Volna resolves **one track** and hands it back in the shape your client already speaks. Your own service uses `/api/v1`. A Lavalink v4 client uses `/v4`. A downloader uses the same URL forms as [ydls](https://github.com/wader/ydls#endpoints). Behind all three is one resolver.

[Release 0.1](https://github.com/Sanceilaks/volna/releases/tag/0.1) is the first version meant to be run.

| Ready now | Not in this release |
| --- | --- |
| One Yandex Music or SoundCloud track | Search, albums, playlists, sets, stations |
| Metadata, a stream, and a file download | Transcoding and byte-range seeking |
| Lavalink v4 load and decode | Discord voice, sessions, and the player socket |
| An optional Redis cache for metadata | A cache for audio |

## Start

```sh
docker run --rm -p 127.0.0.1:8080:8080 ghcr.io/sanceilaks/volna:0.1
curl -f http://127.0.0.1:8080/healthz
```

The image is public for `linux/amd64` and `linux/arm64`. [`latest`](https://github.com/Sanceilaks/volna/pkgs/container/volna) follows the newest stable release. `GET /version` returns the running version as plain text.

Build this tree when you need a change that is not published yet:

```sh
cargo run --locked -p volna-server
docker build -t volna:local .
```

The local binary listens on `127.0.0.1:8080`. The image listens on `0.0.0.0:8080`.

## Use it

SoundCloud needs no token. Yandex Music needs the listener's token on every request. Volna forwards that token only to `api.music.yandex.net`, and only for the request that carried it. The host that sends the audio never sees it.

### Native API

```sh
curl -fsS --get http://127.0.0.1:8080/api/v1/metadata \
  --data-urlencode 'url=https://soundcloud.com/artist/track'
```

The body has these fields:

```json
{
  "id": "20",
  "source": "soundcloud",
  "title": "Night Tide",
  "artist": "Harbor",
  "duration_ms": 185000,
  "artwork_url": null
}
```

Yandex Music uses the same fields, with `"source": "yandex-music"`. A missing field is `null`. For SoundCloud, `artist` is the publisher credit when the source has one, otherwise the uploader.

The same URL streamed, or saved:

```sh
curl -f --get http://127.0.0.1:8080/api/v1/stream \
  -H 'X-Yandex-Music-Token: …' \
  --data-urlencode 'url=https://music.yandex.ru/album/1/track/2' \
  -o track
```

The body is the source file, from the first byte, with the source `Content-Type`. Playback starts at the beginning.

### Lavalink v4

Load one track by its source URL. Pass the Yandex token on this request too.

```sh
curl -fsS --get http://127.0.0.1:8080/v4/loadtracks \
  -H 'X-Yandex-Music-Token: …' \
  --data-urlencode 'identifier=https://music.yandex.ru/album/1/track/2'
```

```json
{
  "loadType": "track",
  "data": {
    "encoded": "<lavalink track>",
    "info": {
      "identifier": "20",
      "isSeekable": false,
      "author": "Harbor",
      "length": 185000,
      "isStream": false,
      "position": 0,
      "title": "Night Tide",
      "uri": "https://music.yandex.ru/album/1/track/2",
      "artworkUrl": null,
      "isrc": null,
      "sourceName": "yandex-music"
    },
    "pluginInfo": {},
    "userData": {}
  }
}
```

`isSeekable` is false. An unknown track, a bad URL, or a page that is not a track comes back as `{"loadType":"empty","data":null}`. A missing or rejected token comes back as `loadType: error`, with the Volna error code in `cause`.

`GET /v4/decodetrack?encodedTrack=` reads one encoded track. `POST /v4/decodetracks` reads a JSON array of them. `GET /v4/websocket` returns `501`: this process does not join a voice channel or keep a player session.

### Downloads

ydls clients can keep their URLs. Volna serves the source file and sets `Content-Disposition: attachment`.

```sh
curl -fL -o track 'http://127.0.0.1:8080/?url=https://soundcloud.com/artist/track'
curl -fL -o track.mp3 'http://127.0.0.1:8080/mp3/https://soundcloud.com/artist/track'
```

`flac` works the same way as `mp3`. Either name succeeds only when the file is already that type. SoundCloud is often `audio/mp4`, so an `mp3` download works only when the source file itself is `audio/mpeg`. Asking for another format, or for `codec`, `time`, `items`, or `retranscode`, returns `501`.

## Track links

| | Yandex Music | SoundCloud |
| --- | --- | --- |
| Credential | `X-Yandex-Music-Token` | None. Volna uses a public website client id |
| Hosts | `music.yandex.ru`, `music.yandex.com` | `soundcloud.com` (`www.` and `m.` too), `on.soundcloud.com`, `api.soundcloud.com`, `api-v2.soundcloud.com`, `w.soundcloud.com`, `player.soundcloud.com`, `p.soundcloud.com` |
| A track | `/album/<album>/track/<track>` or `/track/<track>` | `/<user>/<track>`, an optional private `/<secret>`, a short link that is one track, `/tracks/<id>`, or a player embed `?url=` |

`www.music.yandex.ru` is not a Yandex track host. A profile, an album page, a playlist, a set, or a station is rejected.

## How a request moves

```mermaid
sequenceDiagram
  participant Client
  participant Volna
  participant Source
  Client->>Volna: Track URL
  Volna->>Source: Resolve the track
  Source-->>Volna: Title, artist, duration, artwork
  Client->>Volna: Stream or download
  Volna->>Source: Open the audio
  Source-->>Volna: File bytes
  Volna-->>Client: The same bytes
```

Metadata can be remembered in Redis. Audio cannot: each stream opens a new file URL at the source, and that URL is not reused. If Redis is unset or silent at startup, every lookup goes to the source.

```text
client → volna-server → volna-core → yandex-music | soundcloud
```

`volna-server` owns HTTP. `volna-core` owns the model and the registry. Each provider owns its hosts, its credential, and its upstream calls.

## Configuration

| Variable | Default | Effect |
| --- | --- | --- |
| `VOLNA_BIND` | `127.0.0.1:8080`, or `0.0.0.0:8080` in the image | Listen address |
| `VOLNA_REDIS_URL` | unset | Cache successful metadata lookups |
| `VOLNA_METADATA_TTL_SECS` | `600` | How long a cached lookup lives. `0` leaves Redis unused |
| `RUST_LOG` | `info` | Log filter. In Docker, `-e 'RUST_LOG=warn'` |

The cache key is a hash of the track and the caller credential. The token is not stored. Query strings are not part of the hash.

A request log line has the method, path, source URL, and status. Provider targets use underscores: `RUST_LOG=info,volna=debug,volna_soundcloud=debug,volna_yandex_music=debug`.

## Errors

Native and download failures are JSON.

```json
{"error":"yandex_token_required"}
```

<details>
<summary>Status codes</summary>

| Situation | Status | `error` |
| --- | --- | --- |
| URL is not a usable HTTP URL | 400 | `invalid_url` |
| No provider recognizes the host | 400 | `unsupported_source` |
| Yandex token is missing | 401 | `yandex_token_required` |
| Yandex token header is malformed | 400 | `invalid_yandex_token_header` |
| Yandex rejected the token | 401 | `invalid_yandex_token` |
| Page is not a track | 400 | `yandex_unsupported_path`, `soundcloud_unsupported_path` |
| Track does not exist | 404 | `yandex_not_found`, `soundcloud_not_found` |
| Source cannot be reached | 502 | `yandex_unavailable`, `soundcloud_unavailable` |
| Source payload cannot be read | 502 | `yandex_bad_response`, `soundcloud_bad_response` |
| Download URL has no `url` | 400 | `missing_url` |
| Download path is not a source URL | 404 | `not_found` |
| Download format is not `mp3` or `flac` | 501 | `ydls_format_not_implemented` |
| Download asks for ydls options | 501 | `ydls_options_not_implemented` |
| File is not already the requested type | 501 | `ydls_transcoding_not_implemented` |
| Encoded Lavalink track cannot be read | 400 | `invalid_encoded_track` |
| Operation is not implemented | 501 | `not_implemented` |

Lavalink `loadtracks` does not use this JSON shape. See [Lavalink v4](#lavalink-v4).

</details>

## License

[WTFPL v2](LICENSE). [Contributing](CONTRIBUTING.md).
