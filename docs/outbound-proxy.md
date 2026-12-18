# Outbound proxy configuration

Volna selects outbound routes once at startup, before opening its listener.
Clients are pooled, not rebuilt per request. Proxy addresses are never accepted
from ordinary API requests. Changing routes requires restarting the server.

## Configuration and inheritance

| Variable | Unset behavior | Applies to |
| --- | --- | --- |
| `VOLNA_OUTBOUND_PROXY` | `direct` | Default for all providers |
| `VOLNA_SOUNDCLOUD_PROXY` | Inherit default | SoundCloud |
| `VOLNA_YANDEX_MUSIC_PROXY` | Inherit default | Yandex Music |
| `VOLNA_YOUTUBE_PROXY` | Inherit default | YouTube, including Spotify audio fallback |
| `VOLNA_SPOTIFY_PROXY` | Inherit default | Spotify catalog only |

Every variable accepts `direct`, `http://host:port` or `https://host:port`.
Optional URL userinfo selects Basic proxy authentication, for example
`https://user:password@proxy.internal:8443`. Percent-encode reserved characters
in usernames/passwords (`@` becomes `%40`). IPv6 hosts use brackets. Omitted
ports use the scheme's standard port. Paths other than `/`, queries, fragments,
empty values, non-Unicode values and unsupported schemes fail startup. Errors
name the variable, not its contents. No network probe is made at startup:
unreachable proxies or rejected credentials fail when a request uses the route.

An unset provider override inherits the default. `direct` explicitly disables
the default proxy for that provider. No route honors `HTTP_PROXY`, `HTTPS_PROXY`,
`ALL_PROXY`, `NO_PROXY`, their lowercase variants or system proxy discovery.
In particular, `NO_PROXY=*` cannot bypass a selected proxy. This deliberately
replaces reqwest's former implicit environment-proxy behavior: deployments using
those variables must migrate to the `VOLNA_*` variables.

A failed selected proxy never triggers a retry through another proxy or a direct
connection. Redis connections are not HTTP provider traffic and are unaffected.

## Request coverage

| Provider | Requests using its selected route |
| --- | --- |
| SoundCloud | Website, public client-id scripts, API metadata/search/catalog hydration, supported short-link/embed resolution, transcoding endpoints, HLS playlists/init/segments, audio files |
| Yandex Music | Catalog metadata/search/playlists/albums/download info, download XML descriptions, storage/CDN media |
| YouTube | Watch/search/browse/player documents, player/challenge scripts, supported short links, Google Video media |
| Spotify | Web API track metadata, search, playlists, albums and collection pagination |

Spotify playback tries the separately configured SoundCloud adapter first, then
falls back to the separately configured YouTube adapter. Discovery and media
requests use the selected audio provider's route. A Spotify override affects
only catalog requests, not SoundCloud or YouTube. Existing unsupported URL
forms remain unsupported.
No new transcoding, source recognition or upstream bypass is implied.

Timeouts, byte limits, compression choices and each provider's origin/redirect
policies are unchanged. Proxy routing does not authorize an otherwise forbidden
redirect. Media is still read on demand; dropping the client response drops the
upstream reader rather than starting a background download.

## Schemes, authentication and DNS

HTTP and HTTPS proxy URLs are supported. HTTPS destinations use authenticated
HTTP CONNECT, followed by ordinary end-to-end TLS validation of the origin.
HTTPS proxies additionally encrypt the client-to-proxy connection and validate
the proxy certificate. HTTP destinations use absolute-form requests to the proxy.
Authentication is preemptive Basic; Digest, NTLM and interactive challenge
negotiation are not implemented.

The client resolves the proxy hostname locally. The proxy resolves HTTP
destination hostnames and CONNECT authorities, so destination DNS is delegated
to the proxy. Direct mode resolves the destination locally. DNS and network
policy at the proxy remain the operator's responsibility.

SOCKS5/SOCKS5h were evaluated against reqwest's optional `socks` feature.
`socks5` resolves destination names locally, while `socks5h` delegates them to
the proxy. This release intentionally does not enable that feature: both schemes
(and SOCKS4 variants) are rejected at startup, avoiding an untested additional
authentication/DNS transport. There is no SOCKS-to-HTTP or direct fallback.

## Security and diagnostics

Use only a trusted proxy. It sees destinations, timing and traffic sizes.
For plain HTTP destinations it sees content and provider credentials; it must
strip `Proxy-Authorization` before forwarding to the origin. Basic authentication
to an **HTTP** proxy is plaintext, including the CONNECT handshake: prefer an
HTTPS proxy across untrusted networks. Origin TLS is never disabled. A trusted
TLS-intercepting proxy with a locally installed CA can inspect origin traffic.

Proxy authorization belongs to the proxy, not origin request headers inside a
CONNECT tunnel. The Yandex token remains request-scoped and catalog-only;
neither storage hosts nor other providers receive it. Proxy configuration is
not stored in Redis or metadata responses.

Keep deployment environment files readable only by the service operator. Do not
commit real credentials, put them in source URLs/API requests, bake them into
images or Nix store derivations, or expose them in shell history. Environment
variables can still be inspected by privileged users and deployment tooling.

Startup errors and route Debug output redact proxy addresses and credentials.
The server suppresses reqwest, hyper/hyper-util/hyper-rustls and rustls/
tokio-rustls diagnostics even if `RUST_LOG` requests their trace output: those
libraries can log proxy addresses, authorization or signed URLs. Provider logs
retain only safe failure categories and existing status codes.

Malformed configuration is a startup error. Connection failures log `connect`
(this includes the selected proxy connection and origin TLS/CONNECT failures);
known CONNECT authentication failures log `proxy_auth`. Recognition of the latter
uses the pinned connector's exact diagnostic because reqwest exposes no typed
CONNECT status. Other tunnel failures remain `connect`. For HTTP requests,
proxy authentication failures have HTTP status 407. Upstream HTTP errors retain
provider-specific status/error mapping. Public API errors stay provider-specific
and do not disclose the route; none of these categories enables direct retry.

## Docker and Nix

Copy [the environment example](examples/outbound.env) to a private runtime file,
replace its example addresses and apply restrictive permissions:

```sh
chmod 600 /run/volna/outbound.env
docker run --rm -p 8080:8080 --env-file /run/volna/outbound.env volna:local
```

Proxy `localhost` inside Docker means the container itself. Use a reachable
service name/address and configure the proxy's access controls. Supply custom
trusted CAs through runtime deployment configuration; never disable TLS checks.

For Nix CLI installations, the same private environment file can be sourced at
runtime (do not interpolate secrets into a Nix expression):

```sh
set -a
. /run/volna/outbound.env
set +a
nix run
```

[The NixOS service example](examples/outbound.nix) uses a runtime `EnvironmentFile`
outside the Nix store. Adjust the package input and listener as appropriate.

## Local regression tests and measurements

`cargo test --locked --workspace` runs local fixtures, including authenticated
HTTP and HTTPS proxies, successful TLS CONNECT, metadata/media routing, direct
mode and overrides, ambient-variable isolation, proxy authentication/connection
failure without origin fallback, redirect rejection, pooled requests, token/
proxy-credential isolation and response-drop cancellation. No live proxy,
upstream account or public service is needed.

Run the synthetic loopback pooled-header/first-chunk measurement with:

```sh
cargo test --locked --release -p volna-core --test outbound \
  release_transport_measurement -- --ignored --nocapture
```

On the development host (2026-12-16), after 100 warmup requests and 1,000 measured
requests over one pooled connection per route:

| Route | Headers p50 / p95 | First chunk p50 / p95 |
| --- | --- | --- |
| Direct | 84 / 107 µs | 86 / 110 µs |
| HTTP proxy | 91 / 120 µs | 93 / 123 µs |

The proxy fixture answers absolute-form requests itself; this measures client
routing/pooling and a five-byte response, not forwarding, remote network latency,
TLS handshake cost or production audio throughput. These numbers justify keeping
the normal pooled reqwest path, not adding hot-path routing machinery.
