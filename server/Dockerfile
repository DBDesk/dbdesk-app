# DB Desk Server — the same app, hosted.
#
# Three stages: Node builds the window, Rust builds the engine, and the runtime image holds the result — one
# binary, the UI, and nothing else. There is no interpreter in the image: not Python, not Node.
#
# The engine serves the window itself and, with `DBDESK_SERVER=1`, puts the API behind a login. Put your own TLS
# terminator (Caddy, Traefik, nginx) in front; the container speaks plain HTTP on 8080 to the network you give it.

FROM node:26-alpine AS ui
WORKDIR /src
COPY ui/package.json ui/package-lock.json ./
RUN npm ci
COPY ui/ ./
RUN npm run build

# DuckDB and SQLite are compiled from source (their crates are `bundled`), so the builder needs a C/C++ toolchain
# and cmake — that is the only reason this stage is this long.
FROM rust:1-bookworm AS engine
RUN apt-get update \
 && apt-get install -y --no-install-recommends cmake clang \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY src-sidecar/Cargo.toml src-sidecar/Cargo.lock ./
# A throwaway main keeps the dependency build in its own layer: touching the sources does not recompile the world.
RUN mkdir -p src && echo 'fn main() {}' > src/main.rs && cargo build --release && rm -rf src
COPY src-sidecar/src ./src
RUN touch src/main.rs && cargo build --release

FROM debian:bookworm-slim AS runtime

ENV DBDESK_SERVER=1 \
    DBDESK_HOME=/data \
    HOST=0.0.0.0 \
    PORT=8080

# curl is the healthcheck; ca-certificates is what the outbound TLS (Postgres, MySQL, MCP) trusts.
RUN apt-get update \
 && apt-get install -y --no-install-recommends curl ca-certificates \
 && rm -rf /var/lib/apt/lists/*

COPY --from=engine /src/target/release/dbdesk-sidecar /usr/local/bin/dbdesk-server
COPY --from=ui /src/dist /app/ui

RUN useradd --create-home --uid 10001 dbdesk \
 && mkdir -p /data /app \
 && chown -R dbdesk:dbdesk /data /app
USER dbdesk
WORKDIR /app

VOLUME ["/data"]
EXPOSE 8080

# `/health` is the one path that stays public in server mode, because a healthcheck cannot hold a session.
HEALTHCHECK --interval=30s --timeout=5s --start-period=15s --retries=3 \
  CMD curl -fsS "http://127.0.0.1:${PORT}/health" || exit 1

CMD ["dbdesk-server"]
