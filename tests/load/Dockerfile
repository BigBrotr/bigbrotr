# The collect image of the load test: the release build of the image (the Dockerfile of the repository root) with the
# Cargo feature test-dial of bigbrotr-net, whose dial guard allows loopback, so collect reaches the replay relays
# (docs/spec/code.md#replay). Only tests/load/compose.yaml builds it; no release workflow does.
FROM rust:1.100.1-alpine@sha256:2f8c15e04967a212aa08ed42123f793030e0db65b3d5da840b54cc48ef4bd51b AS build
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY migrations migrations
COPY config config
# What serve embeds, as in the release image.
COPY design/study/system design/study/system
COPY design/brand/png/social-card.png design/brand/png/social-card.png
# No cache of target/, as in the release image: cargo judges a workspace crate fresh by mtime, and COPY keeps the
# mtimes of the context, so a target folder that every checkout of the host shares gave the crates of a checkout that
# built later than the last change here (#1955). The cache keeps only the downloads, checked against Cargo.lock: the
# CARGO_HOME of the release image (its Dockerfile says why its own id).
RUN --mount=type=cache,id=bigbrotr-cargo,target=/cargo \
    CARGO_HOME=/cargo cargo build --release --locked -p bigbrotr --features bigbrotr-net/test-dial \
    && cp target/release/bigbrotr /bigbrotr

FROM scratch
COPY --from=build /bigbrotr /usr/local/bin/bigbrotr
ENV PATH=/usr/local/bin
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/bigbrotr"]
