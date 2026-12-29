# The scratch machine of the power-cut test (docs/spec/code.md#power-cut): QEMU, with a guest of Debian that has its own
# kernel, the two engines of compose.yaml, and the tools for file systems and device-mapper.
ARG CLICKHOUSE
ARG POSTGRES
FROM ${CLICKHOUSE} AS clickhouse
FROM ${POSTGRES} AS guest
RUN apt-get update \
 && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends linux-image-amd64 initramfs-tools \
      e2fsprogs xfsprogs dmsetup python3 util-linux mount kmod procps tzdata \
 && rm -rf /var/lib/apt/lists/*
COPY --from=clickhouse /usr/bin/clickhouse /usr/bin/clickhouse
COPY init.sh /init.sh
RUN chmod 755 /init.sh && mkdir -p /share /cuts /kernel \
 && printf '9p\n9pnet_virtio\nvirtio_blk\nvirtio_pci\n' >> /etc/initramfs-tools/modules && update-initramfs -u \
 && cp /boot/vmlinuz-* /kernel/vmlinuz && cp /boot/initrd.img-* /kernel/initrd
FROM debian:trixie-slim
RUN apt-get update \
 && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends qemu-system-x86 e2fsprogs \
 && rm -rf /var/lib/apt/lists/*
COPY --from=guest / /guest
RUN mkdir /vm && mv /guest/kernel/vmlinuz /guest/kernel/initrd /vm/ && truncate -s 6G /vm/root.img \
 && mkfs.ext4 -q -d /guest /vm/root.img && rm -rf /guest && chmod -R a+rX /vm
