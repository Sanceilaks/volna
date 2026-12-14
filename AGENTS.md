# Volna

- Keep repository documentation, code comments, log messages, and user-facing strings in English.
- Respect workspace boundaries. The server registers adapters and handles HTTP protocols. Core owns shared types and selects providers through the registry. Each adapter recognizes its own source URLs, declares and validates its credentials, and handles upstream requests. Dependencies flow from server to providers to core.
- Consult the specifications linked in [CONTRIBUTING.md](CONTRIBUTING.md) when changing compatibility endpoints. Claim support only for behavior that clients can use.
- Pass `X-Yandex-Music-Token` only to the Yandex Music adapter for the current request. Keep tokens out of URLs, logs, global state, and shared caches. Validate upstream destinations and redirects before sending credentials.
- Reuse HTTP clients. Preserve backpressure and cancel media reads when clients disconnect. Use measurements to justify additional complexity on hot paths.
- Use `idiomatic-rust` for Rust code, `async-rust` for Tokio and concurrency, and `rust-observability` for logging. Load other relevant skills from `.agents/skills/`. Their revisions are recorded in `skills-lock.json`.
- Log through `log`. Initialize the logger in the server binary and configure its filter through `RUST_LOG`.
- Update documentation alongside public contract changes. Run the checks in [CONTRIBUTING.md](CONTRIBUTING.md).

## External issue-tracker and repository links

- Open YouTrack and GitLab links through their configured MCP integrations first.
- Use a browser only if the relevant integration is unavailable, cannot access the target, or does not support the required operation. State the reason for the fallback.
