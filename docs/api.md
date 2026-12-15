# API reference

SoundCloud, YouTube, and Spotify need no caller credentials. Yandex Music needs the listener's token on every request. Volna forwards that token only to `api.music.yandex.net`, and only for the request that carried it. The host that sends the audio never sees it.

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

The other source values are `yandex-music`, `youtube`, and `spotify`. A missing field is `null`. For SoundCloud, `artist` is the publisher credit when the source has one, otherwise the uploader. For YouTube, `artist` is the uploader.

### Playlist metadata

For a playlist URL, `GET /api/v1/metadata?url=...` returns a JSON array
of track objects with the same fields as above, in source order. Repeated tracks
are preserved; an empty playlist returns `[]`. No audio is opened.

```sh
curl -fsS --get http://127.0.0.1:8080/api/v1/metadata \
  --data-urlencode 'url=https://www.youtube.com/watch?v=Dtbfj8uJyH4&list=PLz4yJQCoYRHWIEkIqyCPYh10gmJ5L6H3B'
```

| Source | Playlist links |
| --- | --- |
| YouTube | `/playlist?list=<id>` and watch or `youtu.be` links with `list=<id>` |
| SoundCloud | `/<user>/sets/<name>`, API `/playlists/<id>`, and player embeds of these links |
| Spotify | `/playlist/<id>`, including localized and embed links |
| Yandex Music | `/users/<user>/playlists/<kind>`, with `X-Yandex-Music-Token` on this request |

YouTube follows continuation pages and skips private, deleted, live, and upcoming
entries that have no on-demand track metadata. It fails rather than truncating
when pagination loops or exceeds 100 continuation pages or 10,000 tracks.
SoundCloud hydrates track IDs omitted from the initial set details.
Yandex entries without embedded track details are skipped.
Spotify returns the public embed's track catalog; artwork is `null` and the artist
is the embed's subtitle. Spotify may expose only a subset of a large playlist.
If the embed reports a total larger than its catalog, the request fails with
`spotify_playlist_incomplete` rather than returning that known-incomplete list.
Upstream document size limits can also reject very large playlists.

Playlist lookups bypass the single-track Redis cache. Single-track responses,
streaming, downloads, and Lavalink behavior are unchanged.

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

ydls clients can download original audio or request an available `m4a`, `mp3`,
or `flac` representation. Downloads use `Content-Disposition: attachment`.

```sh
curl -fL -o track 'http://127.0.0.1:8080/?url=https://soundcloud.com/artist/track'
curl -fL -o track.m4a 'http://127.0.0.1:8080/m4a/https://www.youtube.com/watch?v=aqz-KE-bpKQ'
curl -fL --get -o track.m4a http://127.0.0.1:8080/ \
  --data-urlencode 'format=m4a' \
  --data-urlencode 'url=https://www.youtube.com/watch?v=aqz-KE-bpKQ'
```

M4A returns MPEG-4 audio with `Content-Type: audio/mp4`. For YouTube, Volna
selects a compatible AAC representation before opening the audio. Spotify
links use the requested format when attempting YouTube results. Other sources
can serve their selected audio when it already matches the requested format.
Formats that would require conversion, and the `codec`, `time`, `items`, and
`retranscode` options, return `501`.

## Track links

| | Yandex Music | SoundCloud |
| --- | --- | --- |
| Credential | `X-Yandex-Music-Token` | None. Volna uses a public website client id |
| Hosts | `music.yandex.ru`, `music.yandex.com` | `soundcloud.com` (`www.` and `m.` too), `on.soundcloud.com`, `api.soundcloud.com`, `api-v2.soundcloud.com`, `w.soundcloud.com`, `player.soundcloud.com`, `p.soundcloud.com` |
| A track | `/album/<album>/track/<track>` or `/track/<track>` | `/<user>/<track>`, an optional private `/<secret>`, a short link that is one track, `/tracks/<id>`, or a player embed `?url=` |

`www.music.yandex.ru` is not a Yandex track host. Profiles, album pages, and
stations are rejected. Playlists and sets are supported only by native metadata.

YouTube accepts `/watch?v=<video-id>` on `youtube.com`, `www.youtube.com`,
`m.youtube.com` and `music.youtube.com`, and `youtu.be/<video-id>`. A watch
link with a playlist parameter loads the playlist for native metadata and only
the specified video for streaming and Lavalink. The adapter
supports public, on-demand videos with a direct audio format available to the
anonymous client. YouTube can restrict playback by video, location, or server
IP. Live streams, live replays, and videos requiring sign-in are outside this
contract. The container runs the bundled EJS player-script solver in QuickJS-NG.

Spotify accepts `https://open.spotify.com/track/<id>`, including Spotify's
localized track URLs and embed links. Metadata and Lavalink track loading use
Spotify's public embed catalog and keep the Spotify ID, artist credits, duration,
and artwork. When streaming or downloading, Volna searches YouTube by the
track title and adds the lead artist when available. It tries videos in order
on the first results page and returns the first audio stream it can open.
The result can be a different recording or version of the Spotify track.
If the search returns no candidate videos, streaming returns
`spotify_youtube_no_match`. If playback fails for every candidate, streaming
returns a playback error. When a format is requested, Volna advances past a
video that lacks that format. Playlist metadata is supported as described above;
album and podcast links are outside this contract.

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
| YouTube URL does not identify a supported video or playlist, or the video is live or a live replay | 400 | `youtube_unsupported_path`, `youtube_live_unsupported` |
| The video is unavailable | 404 | `youtube_not_found` |
| YouTube refused anonymous playback | 502 | `youtube_playback_restricted` |
| YouTube returned no usable direct audio format | 502 | `youtube_no_audio` |
| YouTube or its audio host failed, or its response could not be read | 502 | `youtube_unavailable`, `youtube_bad_response` |
| YouTube player challenge could not be solved or the solver was busy | 502 | `youtube_solver_failed`, `youtube_solver_busy` |
| Spotify URL does not identify a track | 400 | `spotify_unsupported_path` |
| Spotify track, Spotify playlist, or a candidate YouTube video could not be found | 404 | `spotify_not_found`, `spotify_youtube_no_match` |
| Spotify embed catalog could not be reached or read | 502 | `spotify_unavailable`, `spotify_bad_response` |
| Spotify embed reports an incomplete playlist catalog | 502 | `spotify_playlist_incomplete` |
| YouTube search could not be reached or read | 502 | `youtube_search_unavailable`, `youtube_search_bad_response` |
| Track does not exist | 404 | `yandex_not_found`, `soundcloud_not_found` |
| Source cannot be reached | 502 | `yandex_unavailable`, `soundcloud_unavailable` |
| Source payload cannot be read | 502 | `yandex_bad_response`, `soundcloud_bad_response` |
| Download URL has no `url` | 400 | `missing_url` |
| Download path is not a source URL | 404 | `not_found` |
| Download format is unsupported | 501 | `ydls_format_not_implemented` |
| Download asks for ydls options | 501 | `ydls_options_not_implemented` |
| Requested format would require conversion | 501 | `ydls_transcoding_not_implemented` |
| Encoded Lavalink track cannot be read | 400 | `invalid_encoded_track` |
| Operation is not implemented | 501 | `not_implemented` |

Lavalink `loadtracks` does not use this JSON shape. See [Lavalink v4](#lavalink-v4).

## Caching and logging

The cache key hashes the canonical track URL and the caller credential. YouTube and Spotify use canonical URLs built from their source IDs. Other adapters use the scheme, host, and path. The token is not stored.

A request log line has the method, path, source URL, and status. Provider targets use underscores: `RUST_LOG=info,volna=debug,volna_soundcloud=debug,volna_yandex_music=debug,volna_youtube=debug,volna_spotify=debug`.

Use `RUST_LOG=info,volna_youtube=debug` to diagnose YouTube playback. Each
adapter operation has a `request_id`. The log records the video ID, guest
context availability, upstream HTTP status and latency, the player
playability status and recognized reason, attempted audio format IDs, solver
results, and CDN responses. A CDN can reject playback without giving a
reason. Logs record that an error body was empty or unclassified when
appropriate. Guest IDs, raw upstream error text, challenge values and
signed media URLs are excluded.
