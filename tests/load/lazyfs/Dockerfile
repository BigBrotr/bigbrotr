# The ClickHouse of the crash drill (docs/spec/code.md#crash-drill): the image of tests/load/compose.yaml with its data
# folder on LazyFS, a FUSE file system whose own page cache keeps every write until an fsync, so a drop of that cache
# loses what the engine did not sync, as a power loss does. A guest page-cache drop would not: this VM is a QEMU guest
# on a ZFS zvol, whose host keeps its own cache. Only tests/load/crash.yaml builds it.
FROM ubuntu:22.04@sha256:f8094bc50f643efc04935a4bc01e4050c7e117cfaefc6653c8215aa876f7762f AS build
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates cmake g++ git libfuse3-dev make
# LazyFS main of 2026-11-12, after 0.3.1: the first commit whose statfs reports the space of the folder below (0.3.1
# reports 0 bytes, and ClickHouse refuses every insert with NOT_ENOUGH_SPACE) and whose directory listing keeps the
# file sizes. Its build would fetch toml11 by a tag and spdlog by a tarball with no hash: both are fetched here by
# hash instead, into the folders where the build of LazyFS looks for them, and CMake builds from those folders.
ARG LAZYFS_COMMIT=3edad01aa936b81fed9bd64e47e725fc5ef6c977
# toml11 v3.7.1
ARG TOML11_COMMIT=dcfe39a783a94e8d52c885e5883a6fbb21529019
# spdlog v1.10.0
ARG SPDLOG_SHA256=697f91700237dbae2326b90469be32b876b2b44888302afbc7aceb68bcfe8224
RUN git clone https://github.com/dsrhaslab/lazyfs /lazyfs && cd /lazyfs && git checkout "$LAZYFS_COMMIT"
# LazyFS refuses every rename flag with EINVAL, and ClickHouse then refuses CREATE OR REPLACE of an existing view and
# EXCHANGE TABLES (renameat2 RENAME_EXCHANGE: "System call renameat2() is not supported", migration 0008, #1945). The
# patch passes RENAME_NOREPLACE and RENAME_EXCHANGE to the folder below, as ext4, XFS and ZFS 2.2 take them, and
# swaps the paths in the cache of LazyFS, so that unsynced pages follow their file.
COPY rename-flags.patch /lazyfs/
RUN git -C /lazyfs apply rename-flags.patch
WORKDIR /lazyfs/libs/libpcache/build/_deps
RUN git clone https://github.com/ToruNiina/toml11 toml-src && git -C toml-src checkout "$TOML11_COMMIT" \
    && git -C toml-src rev-parse HEAD | grep -qx "$TOML11_COMMIT"
ADD https://github.com/gabime/spdlog/archive/v1.10.0.tar.gz spdlog.tar.gz
RUN echo "$SPDLOG_SHA256  spdlog.tar.gz" | sha256sum -c \
    && mkdir spdlog-src && tar xzf spdlog.tar.gz --strip-components 1 -C spdlog-src
WORKDIR /lazyfs/libs/libpcache/build
RUN cmake -DFETCHCONTENT_FULLY_DISCONNECTED=ON -DFETCHCONTENT_SOURCE_DIR_TOML="$PWD/_deps/toml-src" \
      -DFETCHCONTENT_SOURCE_DIR_SPDLOG="$PWD/_deps/spdlog-src" .. \
    && cmake --build .
WORKDIR /lazyfs/lazyfs/build
RUN cmake -DLAZYFS_BUILD_TESTS=OFF .. && cmake --build .

# The ClickHouse image is Ubuntu 22.04 too, so the build links the same libc and libfuse3.
FROM clickhouse/clickhouse-server:26.8
RUN apt-get update && apt-get install -y --no-install-recommends fuse3 && rm -rf /var/lib/apt/lists/*
COPY --from=build /lazyfs/lazyfs/build/lazyfs /usr/local/bin/lazyfs
COPY --from=build /lazyfs/libs/libpcache/build/libpcache.so* /usr/local/lib/
RUN ldconfig
COPY lazyfs.toml /etc/lazyfs.toml
COPY drill-clickhouse drill-crash drill-lazyfs /usr/local/bin/
ENTRYPOINT ["/usr/local/bin/drill-clickhouse"]
