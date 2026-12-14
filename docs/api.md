# API reference

SoundCloud needs no token. Yandex Music needs the listener's token on every request. Volna forwards that token only to `api.music.yandex.net`, and only for the request that carried it. The host that sends the audio never sees it.

## Native API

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

## Lavalink v4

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

## Downloads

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

## Errors

Native and download failures are JSON.

```json
{"error":"yandex_token_required"}
```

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

## Caching and logging

The cache key is a hash of the track and the caller credential. The token is not stored. Query strings are not part of the hash.

A request log line has the method, path, source URL, and status. Provider targets use underscores: `RUST_LOG=info,volna=debug,volna_soundcloud=debug,volna_yandex_music=debug`.
