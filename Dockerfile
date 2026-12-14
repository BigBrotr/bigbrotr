# The one image of every role and the CLI (docs/spec/deploy.md#services): a static musl binary on an empty base.
#   docker compose build collect
# The build stage: the toolchain of rust-toolchain.toml (deploy::image_toolchain_is_pinned holds the two equal),
# pinned by digest, and the versions of Cargo.lock (--locked). No test feature: the release dial guard
# (docs/spec/collect.md#dial-guard). The trust roots of wss are compiled in (webpki-roots), so the image needs no
# certificate store, and no shell or libc: the binary is all it holds.
FROM rust:1.100.1-alpine@sha256:2f8c15e04967a212aa08ed42123f793030e0db65b3d5da840b54cc48ef4bd51b AS build
# musl-dev: the C parts of ring and secp256k1-sys link against musl statically.
RUN apk add --no-cache musl-dev
WORKDIR /src
# Only the inputs of the build. rust-toolchain.toml stays out: rustup would fetch its clippy and rustfmt here.
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY migrations migrations
COPY config config
# The cache mounts keep the downloads and the compiled dependencies between builds; the binary leaves the mount.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p bigbrotr \
    && cp target/release/bigbrotr /bigbrotr

FROM scratch
COPY --from=build /bigbrotr /usr/local/bin/bigbrotr
ENV PATH=/usr/local/bin
# Not root: no user database in the image, so a number (docs/spec/security.md, container settings). The release
# Compose of v0.3 runs every role as the operator's uid in its place.
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/bigbrotr"]
