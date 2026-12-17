# The ClickHouse of the crash drill (docs/spec/code.md#crash-drill): the image of tests/load/compose.yaml with its data
# folder on LazyFS, a FUSE file system whose own page cache keeps every write until an fsync, so a drop of that cache
# loses what the engine did not sync, as a power loss does. A guest page-cache drop would not: this VM is a QEMU guest
# on a ZFS zvol, whose host keeps its own cache. Only tests/load/crash.yaml builds it.
FROM ubuntu:22.04@sha256:f8094bc50f643efc04935a4bc01e4050c7e117cfaefc6653c8215aa876f7762f AS build
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates cmake g++ git libfuse3-dev make
# LazyFS main of 2026-11-12, after 0.3.1: the first commit whose statfs reports the space of the folder below (0.3.1
# reports 0 bytes, and ClickHouse refuses every insert with NOT_ENOUGH_SPACE) and whose directory listing keeps the
# file sizes. Its build fetches toml11 v3.7.1 and spdlog v1.10.0 at their tags.
ARG LAZYFS_COMMIT=3edad01aa936b81fed9bd64e47e725fc5ef6c977
RUN git clone https://github.com/dsrhaslab/lazyfs /lazyfs && cd /lazyfs && git checkout "$LAZYFS_COMMIT" \
    && cd libs/libpcache && ./build.sh && cd ../../lazyfs && ./build.sh

# The ClickHouse image is Ubuntu 22.04 too, so the build links the same libc and libfuse3.
FROM clickhouse/clickhouse-server:26.8
RUN apt-get update && apt-get install -y --no-install-recommends fuse3 && rm -rf /var/lib/apt/lists/*
COPY --from=build /lazyfs/lazyfs/build/lazyfs /usr/local/bin/lazyfs
COPY --from=build /lazyfs/libs/libpcache/build/libpcache.so* /usr/local/lib/
RUN ldconfig
COPY lazyfs.toml /etc/lazyfs.toml
COPY drill-clickhouse drill-crash /usr/local/bin/
ENTRYPOINT ["/usr/local/bin/drill-clickhouse"]
