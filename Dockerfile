# syntax=docker/dockerfile:1

# 1. Frontend: static files in /web/build. Built on the builder platform,
# not the target: the output is static files the target binary embeds, so
# a linux/arm64 image does not need an emulated Bun on an amd64 builder.
FROM --platform=$BUILDPLATFORM oven/bun:1-slim AS web
WORKDIR /web
COPY web/package.json web/bun.lock ./
RUN bun install --frozen-lockfile
COPY web/ ./
RUN bun run build

# 2. Binary. Ubuntu 26.04 has the OpenSSL 3 and ICU 78 libraries that the
# auth library links (ADR 0006); the runtime stage must use the same release.
FROM ubuntu:26.04 AS chef
RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates curl build-essential pkg-config libssl-dev libicu-dev \
    && rm -rf /var/lib/apt/lists/*
RUN curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
ENV PATH=/root/.cargo/bin:$PATH
RUN cargo install cargo-chef --version 0.1.78 --locked
WORKDIR /src
# The pinned compiler lives in rust-toolchain.toml, the same file CI uses.
# With no argument, rustup toolchain install reads that file.
COPY rust-toolchain.toml ./
RUN rustup toolchain install

# The recipe lists only the dependencies, so the layer below that builds
# them stays cached until Cargo.toml or Cargo.lock change. No cache mount
# on target: layer cache (exported to CI) is what keeps the build.
FROM chef AS planner
COPY Cargo.toml Cargo.lock ./
COPY crates crates
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS build
COPY .cargo .cargo
COPY --from=planner /src/recipe.json recipe.json
RUN cargo chef cook --release --locked -p api --recipe-path recipe.json
COPY Cargo.toml Cargo.lock ./
COPY crates crates
# rust-embed reads the frontend from web/build at compile time.
COPY --from=web /web/build web/build
RUN cargo build --release --locked -p api \
    && cp target/release/unseenarr /unseenarr

# 3. Runtime.
FROM ubuntu:26.04
# The base image lags behind Ubuntu security updates. Upgrade at build time so
# the Trivy gate in CI sees the patched packages.
# Pebble is unused and its bundled Go standard library fails the Trivy gate.
# The layer cache would keep this layer, and its packages, for as long as the
# lines are unchanged. CI and the release workflow pass the date, so the layer
# rebuilds once a day.
ARG APT_REFRESH=unset
RUN echo "package refresh: $APT_REFRESH" && apt-get update && apt-get upgrade -y --no-install-recommends \
    && apt-get install -y --no-install-recommends \
        ca-certificates curl libssl3t64 libicu78 tzdata \
    && rm -f /usr/bin/pebble \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /unseenarr /usr/local/bin/unseenarr
COPY docker/entrypoint.sh /entrypoint.sh
COPY --chmod=755 docker/healthcheck.sh /healthcheck.sh
ENV PUID=1000 PGID=1000 UMASK=022 TZ=UTC
VOLUME /config
EXPOSE 7979
# /healthcheck.sh derives host and port from UNSEENARR_BIND; health answers at
# the root even under a sub-path base URL, so both stay healthy (#377).
HEALTHCHECK --interval=30s --timeout=5s --start-period=20s \
    CMD ["/healthcheck.sh"]
ENTRYPOINT ["/entrypoint.sh"]
