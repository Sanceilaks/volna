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

Because getting one track into your app should not look like this:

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

yt-dlp is a great command-line tool. It is just not a service. Volna is: a long-running server with connection pooling, real HTTP status codes, machine-readable errors, and a stream you can read directly.

## ✨ Features

### 🚀 Blazingly fast™
No interpreter to boot and no process to spawn per request. Async Rust on Tokio, reused connections, and optional Redis caching for metadata.

### 🦀 Memory safe
`unsafe` is forbidden in all of Volna's own crates. Not "discouraged": the compiler refuses to build it.

### 🎧 Four sources, one API
Yandex Music, SoundCloud, YouTube and Spotify. Same endpoints, same JSON, same errors. Your code does not care where the link came from.

### 🎚️ Pick a format
Ask for `m4a`, `mp3` or `flac`, and Volna picks a matching stream when the source has one. It never re-encodes, so what you get is what the source served.

### 🔌 One server, three dialects
| You are | You use |
| --- | --- |
| Writing your own app | REST API at `/api/v1` |
| Running a Lavalink v4 client | Track loading and decoding at `/v4` |
| Coming from [ydls](https://github.com/wader/ydls#endpoints) | The same download URL forms |

### 🌊 Streams, not stockpiles
Audio flows from the source to you as you read it, with backpressure. Nothing piles up on disk, and if you hang up, Volna stops pulling.

### 🔐 Paranoid about your token
It is used for that one request. Never logged, never stored, never shown to the host that serves the audio. Redirects to unexpected places are refused.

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

Play it straight away:

```sh
curl -s 'http://127.0.0.1:8080/?url=https://soundcloud.com/artist/track' | mpv -
```

YouTube works the same way, and you can ask for M4A:

```sh
curl -o track.m4a 'http://127.0.0.1:8080/m4a/https://www.youtube.com/watch?v=aqz-KE-bpKQ'
```

So do Spotify track links:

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
| Spotify | Public tracks | None | **YouTube**, found by title and artist |

Good to know:

- **Spotify audio is a match, not the original.** Metadata comes from Spotify, sound comes from the first playable YouTube result, so it can be a different version of the song.
- **YouTube can say no.** It may restrict playback by video, region, or server IP. Live streams and videos that require signing in are not supported.

Every source is a separate crate behind one `Provider` trait, so [adding another](CONTRIBUTING.md#add-a-provider) does not mean rewriting the server.

## 🚧 Not there yet

Version 0.1 is honest about itself:

- Playlist metadata is available through the native API for all four sources.
  Streaming and Lavalink still operate on single tracks. No album loading or public search API.
- No transcoding or seeking. You get the source file as is.
- Not a full Lavalink server: it loads and decodes tracks but does not play them in Discord.

## 🛠️ Still building

Volna already does the main thing: it takes a link and gives you music. But there is much more on the drawing board.

- 🌋 **A full Lavalink alternative**, ideally drop-in: change the server address and your bot never notices
- 🔎 **Search, albums and playlist playback**
- ⏩ **Seeking** with byte-range requests
- 🎯 **Sharper Spotify matching** by duration and ISRC, so you get the song and not a one-hour loop of it
- 🔑 **Authorization** and a **credential store** for source accounts
- 🧩 **Sharding**
- 📊 **Prometheus metrics**
- 🕵️ **Outbound proxy support**, for when a source dislikes your server's IP
- 🎧 **More services.** As many more as we can manage
- ⚡ **Re-encoding**, preferably zero-copy (as far as physics lets us)

### 🤝 Lend a hand

We don't pretend everything is perfect. Some features are missing, some solutions could be more elegant, and somewhere there is surely a bug waiting for exactly your link.

So all kinds of help count. Add the source you listen to. Rewrite the part that hurts to look at. Tell us what broke and on which track. Suggest something we haven't thought of. Even a fixed typo makes the project better.

Getting started is easy: each source lives in its own crate, and [CONTRIBUTING.md](CONTRIBUTING.md) explains how to build and test everything.

## ⚙️ Configuration

| Variable | Default | Effect |
| --- | --- | --- |
| `VOLNA_BIND` | `127.0.0.1:8080`, or `0.0.0.0:8080` in the image | Listen address |
| `VOLNA_REDIS_URL` | unset | Cache successful metadata lookups |
| `VOLNA_METADATA_TTL_SECS` | `600` | How long a cached lookup lives. `0` leaves Redis unused |
| `RUST_LOG` | `info` | Log filter. In Docker, `-e 'RUST_LOG=warn'` |

Redis is optional and caches metadata only. Tokens are not stored.

## 📚 Documentation

- [API reference](docs/api.md): endpoints, supported links, errors
- [Contributing](CONTRIBUTING.md): building, testing, adding a provider

## Related project

[Acoola Music Bot](https://github.com/Sanceilaks/acoola-music-bot) is a music plugin for Sharkord voice channels. It supports YDLS-compatible streaming servers; see its documentation for configuration. Volna is a separate project, not a required dependency.

## 🙏 Credits

YouTube support runs the player-script solver from [yt-dlp-ejs](https://github.com/yt-dlp/ejs) inside an embedded QuickJS engine, and follows one of yt-dlp's client profiles. We complain about the pipes, not about the people. See [third-party notices](THIRD_PARTY_NOTICES.md).

## 📄 License

[WTFPL v2](LICENSE). Do what the fuck you want.
