# Contributing to Volna

`rust-toolchain.toml` pins the Rust toolchain and selects Clippy and rustfmt. The repository tracks `Cargo.lock` so CI and Docker build the same dependency graph.

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
docker build -t volna:local .
```

## Add a provider

Add a crate under `crates/providers/`, include it in the workspace, and implement `volna_core::Provider`. The adapter owns its supported domains, search prefixes, and credential header name. Register the provider instance when the server starts. Add fields to the shared model when they mean the same thing across providers.

Give each provider a reusable HTTP client with connection pooling, timeouts, and redirect limits. Resolve metadata without downloading the media payload. Stream media with backpressure and stop reading when the client disconnects. Measure performance changes with a release build.

Implement `Provider::open_audio` to enable audio delivery. Resolve the requested track and open the upstream body before returning `AudioStream`. Supply the MIME type and an exact byte length if available. Move the upstream reader into the returned stream so dropping the downstream body releases it. Report startup failures through `ResolveError` and transport failures as errors in the byte stream.

## API contracts

- **Lavalink v4.** Follow the specifications for `loadtracks`, track encoding, sessions, WebSocket events, and player controls. Compatibility with Discord music bots requires Discord voice support. [REST API](https://lavalink.dev/api/rest) · [WebSocket API](https://lavalink.dev/api/websocket)
- **ydls.** Preserve both request forms, raw URL parsing in the path, format and option parameters, and streaming responses. [ydls endpoints](https://github.com/wader/ydls#endpoints)
- **Volna.** The native API uses its own version prefix, `/api/v1`. Update the README when its HTTP contract changes.

Test network adapters with local fixtures or a mock server. Keep tokens and temporary signed URLs out of logs, errors, and fixtures. Send credentials only to known upstream addresses for the selected provider and validate redirect destinations before forwarding them.

## Agent skills

The Rust skills are vendored under `.agents/skills/` to use in this repository. See [skills-lock.json](skills-lock.json) for the revision and skill list, and [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for the license.

Use English for repository documentation, code comments, log messages, and user-facing strings.
