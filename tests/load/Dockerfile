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
# Its own cache id: the target folder of a test-dial build never mixes with the one of the release image.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,id=bigbrotr-loadtest-target,target=/src/target \
    cargo build --release --locked -p bigbrotr --features bigbrotr-net/test-dial \
    && cp target/release/bigbrotr /bigbrotr

FROM scratch
COPY --from=build /bigbrotr /usr/local/bin/bigbrotr
ENV PATH=/usr/local/bin
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/bigbrotr"]
