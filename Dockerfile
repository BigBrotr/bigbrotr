# The one image of every role and the CLI (docs/spec/deploy.md#services, #platforms): a static musl binary on an
# empty base, and the same binary alone for the release tarball (docs/spec/deploy.md#static-binary).
#   docker build -t bigbrotr .                                          the image
#   docker build --target binary --output type=local,dest=out .         out/bigbrotr, the bytes of the image's binary
# Its version names the build (docs/spec/collect.md#user-agent), by an argument of each of the two commands:
#   --build-arg BIGBROTR_BUILD_COMMIT=$(git rev-parse HEAD)             0.1.0+<7 digits of the commit>
#   none                                                                0.1.0+0000000, the null id of git
#   --build-arg BIGBROTR_RELEASE=yes                                    0.1.0; only the release workflow
# The build stage: the toolchain of rust-toolchain.toml (deploy::image_toolchain_is_pinned holds the two equal),
# pinned by digest, with musl-dev and gcc in it (the C parts of ring and secp256k1-sys), so no package is fetched;
# the versions of Cargo.lock (--locked). No test feature: the release dial guard (docs/spec/collect.md#dial-guard).
# It builds for the machine that it runs on, x86_64 or aarch64 (docs/spec/deploy.md#platforms): the base has both, and
# musl is the default of its toolchain on each. An image of the other machine is built on that machine, not here.
# The trust roots of wss are compiled in (webpki-roots), so the image needs no certificate store, and no shell or
# libc: the binary is all it holds.
FROM rust:1.100.1-alpine@sha256:2f8c15e04967a212aa08ed42123f793030e0db65b3d5da840b54cc48ef4bd51b AS build
WORKDIR /src
# Only the inputs of the build. rust-toolchain.toml stays out: rustup would fetch its clippy and rustfmt here.
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY migrations migrations
COPY config config
# What serve embeds: the stylesheet, the fonts and the signs, and the picture beside a shared link
# (crates/serve/src/web/assets.rs).
COPY design/study/system design/study/system
COPY design/brand/png/social-card.png design/brand/png/social-card.png
# No cache of target/: cargo finds a workspace crate fresh by mtime, and COPY keeps the mtimes of the context, so a
# checkout older than a cached output would give the old binary; the cache saved 13 s of 2 min 32 s (the lto link).
# The cache keeps only downloads, checked against Cargo.lock. It is CARGO_HOME, so the lock of cargo on its package
# cache is in it too: two builds at once take turns on a download, not on the whole build. Two builds of one commit
# give the same bytes. Its own id: the default id is the target, which any other Dockerfile on the host can share and
# fill, and cargo does not check an unpacked source again.
# The default of the commit marks a build that names none, so no image passes for a release by mistake.
ARG BIGBROTR_BUILD_COMMIT=0000000000000000000000000000000000000000
ARG BIGBROTR_RELEASE=no
# Cargo features, for the test build of a push run of dev alone (docs/spec/code.md#artefacts): empty in a release.
ARG FEATURES=
# The cargo profile: "train" in the run of a merge train alone (Cargo.toml).
ARG PROFILE=release
RUN --mount=type=cache,id=bigbrotr-cargo,target=/cargo \
    if [ "$BIGBROTR_RELEASE" = yes ]; then unset BIGBROTR_BUILD_COMMIT; fi \
    && target=$(rustc -vV | sed -n 's/^host: //p') \
    && CARGO_HOME=/cargo cargo build --profile "$PROFILE" --locked --target "$target" -p bigbrotr --features "$FEATURES" \
    && cp "target/$target/$PROFILE/bigbrotr" /bigbrotr

FROM scratch AS binary
COPY --from=build /bigbrotr /bigbrotr

FROM scratch
COPY --from=build /bigbrotr /usr/local/bin/bigbrotr
ENV PATH=/usr/local/bin
# Not root: no user database in the image, so a number (docs/spec/security.md#containers). The release Compose
# runs every role as the operator's uid in its place (docs/spec/deploy.md#hardening).
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/bigbrotr"]
