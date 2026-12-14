# syntax=docker/dockerfile:1
FROM rust:1.98.0-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --locked --release -p volna-server && \
    install -Dm755 target/release/volna /out/volna

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /out/volna /usr/local/bin/volna
COPY LICENSE THIRD_PARTY_NOTICES.md /usr/share/doc/volna/
COPY crates/providers/youtube/vendor/LICENSE /usr/share/doc/volna/yt-dlp-ejs-LICENSE
ENV VOLNA_BIND=0.0.0.0:8080
EXPOSE 8080
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/volna"]
