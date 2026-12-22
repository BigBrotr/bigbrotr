Title: The image of a version tag holds the release compose.yaml, which pins the runtime image built before it
Type: Feature
Labels: critical
Milestone: v0.3
Lane: deploy
Locks: ci
Depends on: #565

**Goal.** `docker run ghcr.io/bigbrotr/bigbrotr:<version> init` can write the `compose.yaml` of its own release, and no image names its own digest.

**Context.** `docs/spec/deploy.md#compose` (the three steps of a release build, the test), `docs/spec/cli.md#init` (the row `compose.yaml` of what `init` writes), `docs/spec/deploy.md#hardening` and `#signed-releases` (every image is pinned by digest in the release `compose.yaml`; the release attaches the file). #565 builds the release artefacts from a version tag: one image, then the file that pins it. `init` of #615 copies the file from `/usr/share/bigbrotr/compose.yaml`.

**Design.** The release job builds in this order: the runtime image, pushed with the tag `<version>-runtime` (`dev-<sha>-runtime` for a candidate build), so that a registry cleanup does not remove it as an image that nothing names; `compose.yaml`, joined as #564 joins it, with the digest of the runtime image and of each engine; then the image of the tag, `FROM` the runtime image by digest plus one `COPY` of the file to `/usr/share/bigbrotr/compose.yaml`. The tag `<version>` and the candidate tag `dev-<sha>` name the second image; every service of the file runs the first. `SHA256SUMS` holds the file as before. Out of scope: `init` itself (#615), the attestation of both images (v0.7).

**Acceptance**
- [ ] `release::tag_image_holds_the_release_compose` (hosted CI, the candidate build): the file in the image of the tag equals the attached `compose.yaml`, byte for byte
- [ ] `release::compose_pins_the_runtime_image`: the `image:` line of the BigBrotr services names the digest of the runtime image, and the image of the tag is that image plus one layer
- [ ] `release::init_from_the_tag_image`: `docker run … init --yes` from the image of the tag, then `docker compose up -d --wait`, starts every role
