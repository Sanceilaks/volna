<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/logo-dark.svg">
    <img src="docs/logo.svg" width="360" alt="Volna">
  </picture>
</p>

<p align="center">
  <a href="https://github.com/Sanceilaks/volna/releases/latest"><img src="https://img.shields.io/github/v/release/Sanceilaks/volna" alt="Latest release"></a>
  <a href="https://github.com/Sanceilaks/volna/actions/workflows/ci.yml"><img src="https://github.com/Sanceilaks/volna/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <img src="https://img.shields.io/badge/rust-blazingly%20fast%E2%84%A2-orange?logo=rust" alt="Blazingly fast">
  <img src="https://img.shields.io/badge/unsafe-forbidden-success" alt="unsafe forbidden">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-WTFPL-lightgrey" alt="WTFPL"></a>
  <a href="#nix"><img src="https://img.shields.io/badge/Nix-flake-5277C3?logo=nixos&amp;logoColor=white" alt="Nix flake"></a>
</p>

<p align="center">
  <b>English</b> · <a href="README.ru.md">Русский</a>
</p>

<h3 align="center">Paste a link. Get the music. No pipes attached.</h3>

<p align="center">
  A blazingly fast™, memory-safe music gateway written in Rust, of course.<br>
  Yandex Music, SoundCloud, YouTube and Spotify links behind one HTTP API.
</p>

<p align="center">
  <a href="#-why-does-this-exist">Why</a> ·
  <a href="#-features">Features</a> ·
  <a href="#-quick-start">Quick start</a> ·
  <a href="#-sources">Sources</a> ·
  <a href="#%EF%B8%8F-still-building">Still building</a> ·
  <a href="#-configuration">Configuration</a> ·
  <a href="docs/api.md">API reference</a>
</p>

## 🤔 Why does this exist?

Because getting a single track into your app shouldn't look like this:

```python
# spawn a Python program, babysit its stdout, hope for the best
proc = subprocess.Popen(["yt-dlp", "-o", "-", url], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
# now drain stderr, parse errors out of text, handle timeouts,
# kill zombies, and pipe the bytes somewhere yourself
```

It should look like this:

```sh
curl -o track 'http://127.0.0.1:8080/?url=https://soundcloud.com/artist/track'
```

yt-dlp is a great command-line tool. It just isn't a service. Volna is: a long-running server with connection pooling, proper HTTP status codes, machine-readable errors, and a stream you can read straight from the response.

## ✨ Features

### 🚀 Blazingly fast™
No interpreter to boot and no process to spawn per request. Async Rust on Tokio, reused connections, and optional Redis caching for metadata.

### 🦀 Memory safe
`unsafe` is forbidden in every Volna crate. Not "discouraged": it simply won't compile.

### 🎧 Four sources, one API
Yandex Music, SoundCloud, YouTube and Spotify. Same endpoints, same JSON shape, same error format. Your code never has to care where a link came from.

### 🎚️ Pick a format
Ask for `m4a`, `mp3` or `flac`, and Volna picks a matching stream when the source has one. It never re-encodes, so what you get is what the source served.

### 📋 Playlist metadata
Pass a playlist link to `/api/v1/metadata` to get an ordered array of tracks from
any of the four sources. Streaming still operates on single tracks.
See the [API reference](docs/api.md#playlist-metadata) for supported links and
provider limits, including Spotify's public embed catalog.

### 🔎 Search and albums
Search YouTube, SoundCloud or Yandex Music with
`/api/v1/search?source=youtube&query=music&limit=10`. Each result includes a
playable source URL; no audio is downloaded. Queries are limited to 512 UTF-8
bytes and results to 1–50 (default 10), from the first search page.
Album links load ordered track arrays through `/api/v1/metadata`.
Lavalink supports `ytsearch:`, `scsearch:` and album collections.
Yandex needs a request token. Spotify search needs server-side
`VOLNA_SPOTIFY_CLIENT_ID` and `VOLNA_SPOTIFY_CLIENT_SECRET`; callers need no Spotify login.
Spotify album metadata requires a verifiably complete public embed catalog. YouTube Music albums use
their public `OLAK5uy_...` playlist links, not `/browse/...` links.
See the [capability matrix and examples](docs/api.md#search-and-albums) for
supported links, pagination limits and errors.

### 🔌 One server, three dialects
| You are | You use |
| --- | --- |
| Writing your own app | REST API at `/api/v1` |
| Running a Lavalink v4 client | Track loading and decoding at `/v4` |
| Coming from [ydls](https://github.com/wader/ydls#endpoints) | The same download URL forms |

### 🌊 Streams, not stockpiles
Audio flows from the source to you as you read it, with backpressure. Nothing piles up on disk, and if you hang up, Volna stops pulling.

### 🔐 Paranoid about your token
It's used for that one request and nothing else: never logged, never stored, never shown to the host serving the audio. Unexpected redirects get turned away.

### 📦 Tiny to deploy
One binary in a slim, non-root Docker image for amd64 and arm64. No Python, no ffmpeg, no sidecars.

## ⚡ Quick start

```sh
docker run --rm -p 127.0.0.1:8080:8080 ghcr.io/sanceilaks/volna:latest
```

Ask what a track is:

```sh
curl --get http://127.0.0.1:8080/api/v1/metadata \
  --data-urlencode 'url=https://soundcloud.com/artist/track'
```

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

Or just play it:

```sh
curl -s 'http://127.0.0.1:8080/?url=https://soundcloud.com/artist/track' | mpv -
```

YouTube works the same way, and you can ask for M4A:

```sh
curl -o track.m4a 'http://127.0.0.1:8080/m4a/https://www.youtube.com/watch?v=aqz-KE-bpKQ'
```

Spotify track links work too:

```sh
curl -o track 'http://127.0.0.1:8080/?url=https://open.spotify.com/track/<id>'
```

Yandex Music links also need your token in the `X-Yandex-Music-Token` header.

### Nix

With flakes enabled:

```sh
nix run .            # build and start Volna on 127.0.0.1:8080
nix develop          # Rust toolchain, rustfmt, Clippy, and build tools
nix build .          # binary at result/bin/volna
```

The dev shell and package use the toolchain pinned in `rust-toolchain.toml`.
Configuration uses the same environment variables as other installations.

## 🎧 Sources

| Source | Links | Token | Audio comes from |
| --- | --- | --- | --- |
| Yandex Music | Tracks | Yours | Yandex Music |
| SoundCloud | Tracks | None | SoundCloud |
| YouTube | Public videos, including `music.youtube.com` and `youtu.be` | None | YouTube, audio only |
| Spotify | Public tracks | None | **SoundCloud** first, then **YouTube** fallback |

Worth knowing:

- **Spotify audio is a match, not the original.** Metadata and identity stay Spotify's. Volna first tries SoundCloud results with matching title/version, artist credits and close duration, then falls back to the existing YouTube lookup. Neither source guarantees the exact recording. This also applies to tracks from Spotify playlists and albums.
- **YouTube can say no.** It may block playback based on the video, region, or your server's IP. Live streams and sign-in-only videos aren't supported.

Every source is a separate crate behind one `Provider` trait, so [adding a new one](CONTRIBUTING.md#add-a-provider) won't have you rewriting the server.

## 🚧 Not there yet

- No transcoding or time seeking. Verified single HTTP byte ranges are available
  for Yandex direct files; see [the capability matrix](docs/api.md#http-byte-ranges).
- Not a full Lavalink server yet: it loads and decodes tracks, but can't play them in Discord.

## 🛠️ Still building

Volna already turns links into music. We're nowhere near done.

**On the roadmap:**

- 🌋 **Drop-in Lavalink replacement.** Point your bot at Volna and it shouldn't know the difference.
- 🔎 **More discovery capabilities**, including advanced catalog search
- ⏩ **Broader byte-range support** beyond Yandex direct files
- 🎯 **Smarter Spotify matching** using duration and ISRC, so you get the song, not the one-hour loop
- 🔑 **Auth**, plus a **credential store** for your source accounts
- 🧩 **Sharding**
- 📊 **Prometheus metrics**
- 🕵️ **Outbound proxy support**, for when a source takes a dislike to your server's IP
- 🎧 **More sources.** The more, the merrier.
- ⚡ **Re-encoding**, preferably zero-copy (as far as physics lets us)

### 🤝 Contributing

Volna isn't perfect, and we won't pretend it is. There are features to build, rough edges to sand down, and almost certainly a link out there that will break it.

Found that link? Open an issue. Want your favorite service supported? Write a provider. Think we got something wrong? Show us a better way. Big rewrites, small fixes, wild ideas, and typo patrol are all welcome.

Each source lives in its own crate, so you can jump in without learning the whole codebase first. [CONTRIBUTING.md](CONTRIBUTING.md) will get you up and running.

## ⚙️ Configuration

| Variable | Default | Effect |
| --- | --- | --- |
| `VOLNA_BIND` | `127.0.0.1:8080`, or `0.0.0.0:8080` in the image | Listen address |
| `VOLNA_REDIS_URL` | unset | Cache successful metadata lookups |
| `VOLNA_METADATA_TTL_SECS` | `600` | How long a cached lookup lives. `0` leaves Redis unused |
| `VOLNA_OUTBOUND_PROXY` | `direct` | Default provider route: `direct`, `http://…`, or `https://…` |
| `VOLNA_SOUNDCLOUD_PROXY` | inherit default | SoundCloud override |
| `VOLNA_YANDEX_MUSIC_PROXY` | inherit default | Yandex Music override |
| `VOLNA_YOUTUBE_PROXY` | inherit default | YouTube override, including Spotify audio |
| `VOLNA_SPOTIFY_PROXY` | inherit default | Spotify catalog and search override, not audio |
| `VOLNA_SPOTIFY_CLIENT_ID` / `VOLNA_SPOTIFY_CLIENT_SECRET` | unset | Spotify application credentials for search; both are required |
| `RUST_LOG` | `info` | Log filter. In Docker, `-e 'RUST_LOG=warn'` |

Redis is optional and caches metadata only. Tokens are not stored.

Outbound routes are validated at startup and use pooled clients for metadata,
search, assets, short links and media. Proxy URLs support Basic authentication
and HTTPS CONNECT. Set an override to `direct` to bypass the default proxy.
`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY` and `NO_PROXY` (including lowercase forms)
are ignored; a failed proxy never triggers a direct retry. SOCKS is not supported.
Only use trusted proxies; HTTP proxy authentication is not encrypted.
See [outbound proxy configuration](docs/outbound-proxy.md) for Docker/Nix
examples, DNS behavior, security limitations and measurements.

## 📚 Documentation

- [API reference](docs/api.md): endpoints, supported links, errors
- [Contributing](CONTRIBUTING.md): building, testing, adding a provider

## Related project

[Acoola Music Bot](https://github.com/Sanceilaks/acoola-music-bot) is a music plugin for Sharkord voice channels. It supports YDLS-compatible streaming servers; see its documentation for configuration. Volna is a separate project, not a required dependency.

## 🙏 Credits

YouTube support runs the player-script solver from [yt-dlp-ejs](https://github.com/yt-dlp/ejs) inside an embedded QuickJS engine, and follows one of yt-dlp's client profiles. We complain about the pipes, not about the people. See [third-party notices](THIRD_PARTY_NOTICES.md).

## 📄 License

[WTFPL v2](LICENSE). Do what the fuck you want.
