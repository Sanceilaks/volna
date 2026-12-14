# Volna

Volna is a Rust HTTP service for media metadata and downloads. It is in early development, with three planned interfaces: Lavalink v4 for Discord clients, ydls for downloads, and a native metadata API.

## Run locally

```sh
cargo run --locked -p volna-server
curl -f http://127.0.0.1:8080/healthz
```

Set `VOLNA_BIND` to change the listen address. The local binary defaults to `127.0.0.1:8080`, and the container defaults to `0.0.0.0:8080`.

The default log level is `info`. Set `RUST_LOG` to change the filter, for example `RUST_LOG=volna=debug`. In Docker, pass it with `-e RUST_LOG=warn`.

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
| `GET /api/v1/metadata?url=…` | Validates the URL and selects a provider. Valid requests to the scaffold return `501` |
| `GET /v4/loadtracks`, `GET /v4/websocket` | Reserved Lavalink v4 endpoints that return `501` |
| `GET /?url=…`, `GET /<URL>`, `GET /<format>/<URL>` | Reserved ydls endpoints that return `501` |

For Yandex Music, send the raw token in the `X-Yandex-Music-Token` header. Missing or blank tokens return `401`. Use HTTPS for remote requests that carry a token. Volna uses client-supplied tokens, scoped to the current request and passed only to the Yandex Music adapter.

The planned metadata response includes `id`, `source`, `title`, `artist`, `duration_ms`, and `artwork_url`. Missing optional fields serialize as `null`.

## Workspace

| Crate | Responsibility |
| --- | --- |
| `volna-server` | Axum, routing, and HTTP contracts |
| `volna-core` | Domain model, provider contract, and provider registry |
| `volna-yandex-music` | Yandex Music adapter |
| `volna-soundcloud` | SoundCloud adapter |

[Contributing](CONTRIBUTING.md) · [WTFPL v2](LICENSE)
