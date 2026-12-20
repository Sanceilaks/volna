# API reference

SoundCloud and YouTube need no caller credentials. Yandex Music and Spotify require a token on every request: `X-Yandex-Music-Token` and `X-Spotify-Token`, respectively. Volna forwards each token only to its selected adapter's API (`api.music.yandex.net` or `api.spotify.com`) for the current request. Audio matching providers and media hosts never receive the Spotify token.

## Outbound transport

Proxy routing is server-side startup configuration, never an API parameter or
request header. The default route is direct; provider overrides can choose an
authenticated HTTP/HTTPS proxy or explicit direct mode. The same provider route
covers metadata, search, playlists/albums, player/challenge assets, supported
short links and media CDN requests. Spotify uses its own route for the catalog,
the SoundCloud route for primary audio lookup/streaming, and the YouTube route
for fallback audio lookup/streaming.

Origin checks, redirect validation, body limits, streaming backpressure and
cancellation remain in effect. Proxy failures use the existing provider
unavailable/error mapping; they do not retry directly or expose proxy addresses
or credentials. Startup configuration errors abort before the listener opens.
SOCKS and ambient proxy variables are unsupported. See
[configuration, DNS and security details](outbound-proxy.md).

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
| SoundCloud | `/<user>/sets/<name>`, API `/playlists/<id>`, player embeds of these links, and public `/<user>/likes`, `/<user>/tracks`, `/<user>/albums`, `/<user>/reposts`, and `/<user>/spotlight` pages |
| Spotify | `/playlist/<id>`, including localized and embed links, with `X-Spotify-Token` |
| Yandex Music | `/users/<user>/playlists/<kind>`, `/playlists/<uuid>`, and `/playlist/<uuid>`, with `X-Yandex-Music-Token` on this request |

YouTube follows continuation pages and skips private, deleted, live, and upcoming
entries that have no on-demand track metadata. It fails rather than truncating
when pagination loops or exceeds 100 continuation pages or 10,000 tracks.
SoundCloud hydrates track IDs omitted from the initial set details.
Public `/<user>/likes`, `/<user>/tracks`, `/<user>/albums`, `/<user>/reposts`,
and `/<user>/spotlight` pages resolve the profile, then follow feed pages of 50
items, at most 200 pages or 10,000 tracks. Repeated tracks stay in upstream
order. Blocked or non-streamable tracks are skipped. Liked, reposted, and
spotlight sets are skipped; `/<user>/albums` expands each album into its tracks
in album order. Empty feeds return `[]`. Missing profiles return `404`. A
private feed that the API refuses fails rather than returning a partial list.
A collection that exceeds the page or track cap, or whose next page leaves the
API origin, fails rather than truncating. Bare profile URLs are not collections.
`on.soundcloud.com` and `snd.sc` short links are expanded first; the redirect
must stay on a SoundCloud host, then the canonical track or collection is resolved.
Yandex owner/kind and UUID playlist links resolve through the catalog and return
the same ordered track array. Entries without embedded track details are skipped.
An empty playlist returns `[]`. An unknown UUID returns `404`. A catalog whose
reported track count does not match the payload fails rather than truncating.
Spotify loads playlist items from the Web API, following pages in order up to
10,000 entries. Repeated tracks are preserved; null, local, episode and explicitly
unplayable entries are skipped. Missing pages or inconsistent counts fail with
`spotify_playlist_incomplete`. Access depends on the token's permissions and
Spotify's API access rules; Spotify-owned editorial playlists may return `404`.
Upstream document size limits can also reject very large playlists.

Playlist lookups bypass the single-track Redis cache. Single-track responses,
streaming and downloads are unchanged.

### Search and albums

```sh
curl -fsS --get http://127.0.0.1:8080/api/v1/search \
  --data-urlencode 'source=youtube' \
  --data-urlencode 'query=Музыка' \
  --data-urlencode 'limit=10'
curl -fsS --get http://127.0.0.1:8080/api/v1/metadata \
  -H 'X-Yandex-Music-Token: …' \
  --data-urlencode 'url=https://music.yandex.ru/album/42'
```

`GET /api/v1/search` requires `source` and `query`. Queries are trimmed and must
contain 1–512 UTF-8 bytes. `limit` defaults to 10 and must be 1–50.
Invalid/missing parameters, unknown parameters (including `cursor` and `offset`),
and invalid limits return `400 {"error":"invalid_search"}`.
An unknown source returns `400 unsupported_source`; a registered source without
search support returns `501 not_implemented`. There is no implicit fan-out.

Search returns an array of the existing metadata fields **plus `url`**, a
canonical source URL usable with `/api/v1/stream?url=...`. SoundCloud uses its
public numeric track API URL rather than guessing a permalink. Empty results
return `[]`. Provider relevance order is preserved; duplicate source/ID pairs
are removed, while distinct recordings/versions keep their own IDs. Filtering
and deduplication can produce fewer than `limit` results.
Only the first limited upstream page is returned. No continuation is exposed
and no claim of an exhaustive search is made.

Album URLs return the same ordered metadata array as playlists, not a new
single-track shape. Disc/track order and repeated entries are preserved;
explicitly unavailable entries are skipped and an empty album returns `[]`.
Malformed links return the provider's `*_unsupported_path`; missing/unavailable
albums return `404` (`yandex_album_unavailable` when explicitly marked unavailable).
Incomplete Yandex and Spotify catalogs return `502 yandex_album_incomplete`
or `spotify_album_incomplete`, never a partial success.
YouTube also rejects a collection whose explicitly reported video count does not
match the encountered entries (`502 youtube_collection_incomplete`).

| Provider/source | Search | Album links | Pagination and limits | Credentials and metadata |
| --- | --- | --- | --- | --- |
| `youtube` | Public YouTube video results | YouTube / YouTube Music `/playlist?list=OLAK5uy_...`, watch links with that list, and `/browse/MPREb_...` album pages. `/browse/OLAK5uy_...` and `/browse/VLOLAK5uy_...` are accepted as the same albums | Search: initial page only. Albums: browse IDs resolve to the public `OLAK5uy_...` playlist, then up to 100 continuations / 10,000 tracks; repeated tokens fail | None. Title, channel, duration and thumbnail; unavailable/live/upcoming entries excluded |
| `soundcloud` | Public track search | Existing `/<user>/sets/<name>` and API `/playlists/<id>` links, including album sets. Profile `/likes`, `/tracks`, `/albums`, `/reposts`, and `/spotlight` pages are playlist collections | Search: first page. Sets: complete embedded list, at most 10,000 items; missing track details hydrated with concurrency 8. Profile feeds: 50 items per page, at most 200 pages or 10,000 tracks | None. Title, publisher/uploader, duration and artwork where available |
| `yandex-music` | Catalog track search | `/album/<numeric-id>` | Search: page 0 only. Albums: ordered volumes, at most 10,000 entries, catalog count must match | Request-scoped `X-Yandex-Music-Token`. Existing track metadata fields |
| `spotify` | Web API track search; first page, up to 50 results | `/album/<id>`, localized and embed variants | Albums and playlists: sequential API pagination, up to 10,000 entries; missing pages or inconsistent counts fail | Request-scoped `X-Spotify-Token`. Track title, artist credits, duration and artwork where available; album tracks inherit album artwork |

All Spotify catalog operations use the official [Web API](https://developer.spotify.com/documentation/web-api):
track metadata, search, playlists, albums and metadata resolution before playback.
`X-Spotify-Token` carries the short-lived OAuth **access token** using the
standard `Bearer <access-token>` scheme. It is not the Spotify client ID, client
secret or refresh token. The bot or other caller obtains it from Spotify's token
endpoint using its own OAuth setup, and refreshes it when it expires. Send the
complete `Bearer <access-token>` value on each request, including
`/v4/loadtracks` and streaming requests. Volna forwards this value as Spotify's
`Authorization` header. Its scopes, account country and
Spotify application access tier determine which catalog entries are accessible.
Volna does not exchange client IDs/secrets, refresh tokens or store access tokens
in adapter state, logs or URLs. A missing token returns `401 spotify_token_required`;
a malformed header returns `400 invalid_spotify_token_header`; a rejected or expired
token returns `401 invalid_spotify_token`. Spotify permission failures return
`401 spotify_access_denied`.

```sh
curl -fsS --get http://127.0.0.1:8080/api/v1/search \
  -H 'X-Spotify-Token: Bearer <access-token>' \
  --data-urlencode 'source=spotify' \
  --data-urlencode 'query=Музыка' \
  --data-urlencode 'limit=10'
```

Spotify streaming uses SoundCloud matching with YouTube fallback,
**not native Spotify playback**. Dedicated YouTube Music search (`ytmsearch:`)
is not supported. Channel, artist and ordinary playlist `/browse/...` pages are
not album links.

Search and album metadata never open audio, bypass Redis, and use
`Cache-Control: no-store`. Clients must resend their provider token when streaming
a chosen track. Existing pooled clients, per-request timeouts, origin/redirect
validation and body limits apply: YouTube documents 6 MiB, SoundCloud API 1 MiB,
Yandex discovery 8 MiB and Spotify API responses 2 MiB per page. Album pagination is sequential;
dropping the request drops in-flight metadata reads.

The examples above are opt-in upstream smoke checks, not CI tests. Local fixtures
cover discovery without real service access. To measure a release-build
search/album lookup and its upstream request count:

```sh
cargo test --locked --release -p volna-yandex-music \
  discovery_metadata_uses_one_request_and_keeps_tokens_out_of_urls -- --nocapture
```

These are local fixture timings, not production network latency. Both operations
make one catalog request and zero media requests, with no per-track lookups.

The same URL streamed, or saved:

```sh
curl -f --get http://127.0.0.1:8080/api/v1/stream \
  -H 'X-Yandex-Music-Token: …' \
  --data-urlencode 'url=https://music.yandex.ru/album/1/track/2' \
  -o track
```

Without `Range`, the body is the source file from the first byte, with the source
`Content-Type`.

### HTTP byte ranges

Native streams and both ydls download forms accept a single `Range` on GET:
`bytes=0-1023` (closed), `bytes=1024-` (open), or `bytes=-1024` (suffix).
Supported representations return `206`, `Content-Range: bytes start-end/total`,
the exact **returned body** `Content-Length`, and `Accept-Ranges: bytes`.
The representation total is distinct from the body length. Oversized ends are
clamped; a suffix longer than the file selects the whole file as a `206`.
Non-overlapping ranges (including a zero suffix or an empty representation)
return `416`, `{"error":"range_not_satisfiable"}`, and `Content-Range:
bytes */total` when the upstream supplies a total.

Malformed/reversed/overflowing ranges, unknown units, multipart ranges and
repeated Range headers are ignored: the response is a normal full `200`, not
multipart. A provider without range support also ignores Range and returns a
full `200` with `Accept-Ranges: none`. Unknown lengths are never guessed.
All responses remain `Cache-Control: no-store`; tokens must be resent.

HEAD is supported on native streams and ydls downloads. It ignores Range and
returns the headers/status of a normal GET with no response body. It opens the
upstream to discover metadata, then drops it **without polling audio chunks**;
it is not a free metadata endpoint. Errors before streaming retain the usual
JSON error shape (HEAD omits its body).

| Provider / representation | Byte ranges | Identity and limitations |
| --- | --- | --- |
| Yandex Music legacy direct file (MP3/AAC/FLAC as selected upstream) | Verified single ranges | A `206` must have the exact requested boundaries, numeric total, matching body length and identity encoding. A full `200` is never relabeled partial. No decrypting, transcoding or segmented seeking. |
| SoundCloud progressive | Not enabled | File selection can move between candidates/previews; no pinned representation/validator contract yet. Full response only. |
| SoundCloud HLS | Not enabled | Concatenated initialization/media segments have no stable global byte offsets/total. Encrypted playlists remain unavailable. |
| YouTube direct audio | Not enabled | Re-solving expiring URLs and selecting formats does not yet provide a pinned representation contract. Full response only; no DASH/HLS seek synthesis. |
| Spotify via YouTube match | Not enabled | A new match can choose another recording/encoding. Range is deliberately ignored, never delegated to a new match as a resume. Use a concrete matched source URL separately, not a Spotify URL, for any future resumable workflow. |
| Transcoded output | Not available | Conversion remains `501`; no temporary whole-file buffering. |

Strong upstream ETags are returned when available on Yandex files. To avoid
combining different representations, save that ETag and send `If-Range:
"saved-etag"` with subsequent ranges. A successful partial response must repeat
that exact strong ETag; a changed or missing validator on `206` is a startup
`502` (`yandex_bad_range_response`), never mixed bytes. An upstream `200` after
If-Range is a full replacement: clients must truncate/restart, **not append**.
Weak ETags, HTTP-date If-Range values, invalid or repeated validators conservatively
disable Range and use a full GET. Without If-Range, reopening only describes the
currently selected representation; identity across requests is not promised.

Yandex media URLs are resolved afresh per request and never cached with
credentials. There is no mid-body URL refresh/retry: transfer failures abort the
body, and the client must reopen with its saved validator. Upstream destinations
and redirects retain the adapter allowlist; only the catalog sees the request
token. Unsupported upstream partial responses fail before headers are committed.
Streaming remains pull-based: no prefix download/discard, detached reader task,
unbounded storage or additional media probe. Disconnect drops the upstream body.
HTTP offsets are **not time seeking**: Lavalink `isSeekable` remains false and
position controls remain unsupported.

#### Opt-in smoke and startup measurements

Start Volna, then set `SOURCE_URL` to an accessible Yandex track and
`YANDEX_MUSIC_TOKEN` privately in your environment. Run:

```sh
VOLNA_RANGE_SMOKE=1 python3 scripts/range-smoke.py
```

The smoke downloads at most 3072 media bytes: a 2048-byte prefix and two
512-byte middle reopens guarded by the same strong ETag. It fails if the
representation does not support verified ranges/validators. It does not print
tokens or signed URLs and never runs in CI. Do not enable request-header tracing.
No real-service smoke result is claimed here: it requires operator credentials
and an accessible representation.

```sh
cargo test --locked --release -p volna-yandex-music range_startup_measurement -- --ignored --nocapture
```

A local release run (200 alternating samples each, reused client, localhost mock,
headers-ready timing, connection closed per request) measured full startup
134.170 µs versus range startup 135.642 µs: +1.472 µs (~1.1%).
Both use one media request and no prefix read. This isolates media-open overhead,
not catalog lookup, DNS/TLS, production latency, or a statistically significant
performance guarantee. The normal no-range path adds no network round trips.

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

`ytsearch:<query>` and `scsearch:<query>` load up to 10 search results as
`{"loadType":"search","data":[<track>,...]}`; empty results use `empty` and
lookup/validation failures use `error`. Supported album links use `loadType:
playlist`, with `data.info` containing `name` and `selectedTrack: -1`,
`data.pluginInfo: {}`, and `data.tracks` containing encoded individual tracks.
Each search/album track has its own canonical `info.uri` and source identifier.
Empty albums retain a collection with `tracks: []`. YouTube album collection
names use the catalog title or the fallback label `YouTube Music album`.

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
links use the requested format when attempting SoundCloud and YouTube results. Other sources
can serve their selected audio when it already matches the requested format.
Formats that would require conversion, and the `codec`, `time`, `items`, and
`retranscode` options, return `501`.

## Track links

| | Yandex Music | SoundCloud |
| --- | --- | --- |
| Credential | `X-Yandex-Music-Token` | None. Volna uses a public website client id |
| Hosts | `music.yandex.ru`, `music.yandex.com` | `soundcloud.com` (`www.` and `m.` too), `on.soundcloud.com`, `snd.sc`, `api.soundcloud.com`, `api-v2.soundcloud.com`, `w.soundcloud.com`, `player.soundcloud.com`, `p.soundcloud.com` |
| A track | `/album/<album>/track/<track>` or `/track/<track>` | `/<user>/<track>`, an optional private `/<secret>`, an `on.soundcloud.com` or `snd.sc` short link, `/tracks/<id>`, or a player embed `?url=` |

`www.music.yandex.ru` is not a Yandex track host. Profiles and stations are
rejected. Albums are metadata collections, not streamable single tracks.
Non-album playlists remain supported only by native metadata.

YouTube accepts `/watch?v=<video-id>` on `youtube.com`, `www.youtube.com`,
`m.youtube.com` and `music.youtube.com`, and `youtu.be/<video-id>`. A watch
link with a playlist parameter loads the playlist for native metadata and only
the specified video for streaming. Lavalink loads album lists as collections
and otherwise resolves the specified video. The adapter
supports public, on-demand videos with a direct audio format available to the
anonymous client. YouTube can restrict playback by video, location, or server
IP. Live streams, live replays, and videos requiring sign-in are outside this
contract. The container runs the bundled EJS player-script solver in QuickJS-NG.

Spotify accepts `https://open.spotify.com/track/<id>`, including Spotify's
localized track URLs and embed links. Metadata and Lavalink track loading use
Spotify's Web API with `X-Spotify-Token` and keep the Spotify ID, artist credits, duration,
and artwork, regardless of the audio provider. Single tracks and tracks loaded
from playlists or albums share the same playback policy:

1. Search one SoundCloud page (at most five candidates) by title and full artist
   credits. Require equal Unicode-lowercased, punctuation/whitespace-normalized
   titles and artist credits, preserving version words. Both durations must be
   known, positive, and within 5 seconds or 5% of Spotify's duration, whichever
   is smaller. Missing evidence is not a match; no ISRC is inferred.
2. Try suitable candidates in search order, opening only until one succeeds in
   the requested format. Success skips YouTube entirely.
3. Empty/unsuitable results, unavailable audio/formats, upstream errors or the
   **8-second total SoundCloud discovery/opening deadline** trigger YouTube.
   The existing YouTube lookup searches by title and lead artist, then opens the
   first playable video on its first results page, skipping incompatible formats.
   Its total discovery/opening deadline is **15 seconds**.

These are heuristic matches, not proof of the same recording. The unchanged
YouTube fallback can return a different version. The deadlines cancel pending
resolution work, not an already opened media transfer; transfer errors do not
switch sources mid-stream. Direct SoundCloud/YouTube links are unchanged.
If neither source has a playable match, return `404 spotify_playback_no_match`;
if resolution encounters an upstream failure/timeout and fallback fails, return
`502 spotify_playback_unavailable`. A final incompatible-format result remains
`501 audio_format_unavailable`.

Playlist metadata is supported as described above;
album metadata is supported under the restrictions above; podcast links are
outside this contract.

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
| Spotify track/playlist not found, or neither playback provider has a match | 404 | `spotify_not_found`, `spotify_playback_no_match` |
| Spotify playback providers failed or exceeded their resolution deadlines | 502 | `spotify_playback_unavailable` |
| Spotify Web API could not be reached or read | 502 | `spotify_unavailable`, `spotify_bad_response` |
| Spotify token is missing | 401 | `spotify_token_required` |
| Spotify token header is malformed | 400 | `invalid_spotify_token_header` |
| Spotify rejected the token, or the token lacks permission | 401 | `invalid_spotify_token`, `spotify_access_denied` |
| Spotify playlist or album pagination is incomplete or exceeds 10,000 entries | 502 | `spotify_playlist_incomplete`, `spotify_album_incomplete` |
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
