# syntax=docker/dockerfile:1
# The image of the probe of issue #957: Node, the probe, and the reference negentropy implementation at a fixed
# commit of github.com/hoytech/negentropy (MIT), fetched here and checked by hash, so no copy of it is committed.
FROM node:24-slim
WORKDIR /probe
ADD --chmod=644 --checksum=sha256:0ccda2fb5343f97a0679442aec55e258cab09ddc775a3f8af87ada7b3c02cb50 \
    https://raw.githubusercontent.com/hoytech/negentropy/fe0bb8ad4d636776e2e16c4f2369c4eae47f1b34/js/Negentropy.js \
    /probe/Negentropy.js
COPY --chmod=755 run /probe/run
COPY --chmod=644 relays.tsv /probe/relays.tsv
ARG COMMIT
ENV COMMIT=$COMMIT
LABEL org.opencontainers.image.revision=$COMMIT
CMD ["node", "/probe/run", "collect"]
