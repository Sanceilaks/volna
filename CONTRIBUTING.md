# Contributing to Volna

Thanks for helping out! Bug reports, fixes, and new sources are all welcome.

## Getting started

You need [rustup](https://rustup.rs). It picks up the right toolchain, including Clippy and rustfmt, from `rust-toolchain.toml`. Docker is only needed to build the image.

Alternatively, run `nix develop` to enter the pinned Rust development shell.
`nix build` builds the server package and runs workspace tests; `nix run` starts it.

```sh
cargo run --locked -p volna-server   # listens on 127.0.0.1:8080
```

## Before you open a pull request

Run the checks:

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
docker build -t volna:local .
```

And keep in mind:

- Write documentation, comments, log messages, and user-facing strings in English. `README.ru.md` is the one translation; keep it in step with `README.md`.
- If you change the HTTP API, update [docs/api.md](docs/api.md) in the same pull request.
- Only claim support for things clients can actually use.
- Commit `Cargo.lock` changes, so CI and Docker build the same dependency graph.

## Project layout

| Crate | Responsibility |
| --- | --- |
| `crates/server` (`volna-server`) | HTTP, protocols, caching |
| `crates/core` (`volna-core`) | Shared types and the provider registry |
| `crates/providers/*` | One adapter per source |

Dependencies point one way: server → providers → core.

## Add a provider

1. Create a crate under `crates/providers/` and add it to the workspace.
2. Implement `volna_core::Provider`. The adapter owns its domains, its credential header, and its upstream requests.
3. Register it where the server starts.

Add a field to the shared model only if it means the same thing across providers.

### HTTP client

- Reuse one client with connection pooling.
- Set timeouts and redirect limits.
- Resolve metadata without downloading the media.

### Audio

Implement `Provider::open_audio` to serve audio:

- Find the track and open the upstream body **before** returning `AudioStream`.
- Provide the MIME type, and the exact byte length if you know it.
- Move the upstream reader into the returned stream, so that dropping the response releases it.
- Respect backpressure, and stop reading when the client disconnects.
- Report startup failures as `ResolveError`, and failures during transfer as errors in the byte stream.

`Provider::open_audio_request` adds request-scoped single byte ranges and strong
If-Range validators. Its default ignores ranges and opens a full representation;
override it only when the adapter can verify upstream status, exact boundaries,
total length, body length and identity. Attach range metadata only after those
checks. Never implement seeking by consuming/discarding the prefix. Keep
representation length separate from returned body length, and document adapter
capabilities in `docs/api.md`. Byte ranges do not imply decoder time seeking.

Measure performance changes with a release build.

## Security rules

These are not negotiable:

- Keep tokens and temporary signed URLs out of logs, errors, URLs, fixtures, global state, and shared caches.
- Send credentials only to known addresses of the selected provider.
- Validate redirect targets before forwarding anything to them.

## Tests

Test network code against local fixtures or a mock server, never against the real services.

## API compatibility

| API | What to follow |
| --- | --- |
| Lavalink v4 | The [REST](https://lavalink.dev/api/rest) and [WebSocket](https://lavalink.dev/api/websocket) specs for track loading, encoding, sessions, events, and player controls. Discord music bots also need voice support. |
| ydls | [Its endpoints](https://github.com/wader/ydls#endpoints): both request forms, raw URL parsing in the path, format and option parameters, streaming responses. |
| Native | Lives under `/api/v1`. |

## Agent skills

Rust skills for coding agents are vendored in `.agents/skills/`. [skills-lock.json](skills-lock.json) records the revision and the list, and [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) covers the license.
