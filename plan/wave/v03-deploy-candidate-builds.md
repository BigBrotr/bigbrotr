Title: Each push run of dev uploads the candidate builds candidate, candidate-test-dial and candidate-next, each image pinned by digest
Type: Feature
Labels: critical
Milestone: v0.3
Lane: deploy
Locks: ci
Depends on: #565

**Goal.** Each push run of `ci.yml` on `dev` uploads the artefacts `candidate`, `candidate-test-dial` and `candidate-next` of `docs/spec/code.md#artefacts` and pushes the images `dev-<sha>-test-dial` and `dev-<sha>-next`, so the held-out scripts find each build with `artefact` of `tests/acceptance/lib.sh`.

**Context.** A push run uploads only `bigbrotr-linux-amd64` today. The scripts of `docs/EXIT.md#v0.3` rows 3, 4, 5, 6 and 15 call `candidate`; row 3 (`v0.3-upgrade.sh`) also `candidate-next` and `tests/upgrade/probe.sql` (missing). A build is the two files that `upgrade --from` reads (`docs/spec/cli.md#upgrade`); #565 writes them for a tag. A push run stays under 600 s (`tests/acceptance/v0.1-ci.sh`): `release-build` took 400 to 518 s, its build step 283 to 412 s (push runs 50646406569 to 50662573832). `DECISIONS.md`, "The candidate builds".

**Design.** One writer of `compose.yaml` and `SHA256SUMS` from an image digest and a version: the step of `release.yml` (#565), one lane-deploy script for both workflows. `candidate`: in `release-build`, after the push of `dev-<sha>`. Two jobs beside it, push runs only, each a build of the root `Dockerfile` with a new argument `FEATURES` (empty in every other build): `test-dial` (`bigbrotr-net/test-dial`) and `next`, from the folder that `tests/upgrade/next` writes: a copy of the checkout with `tests/upgrade/probe.sql` (`-- online`, one empty table) as the next file of `migrations/clickhouse/` and of `CLICKHOUSE` in `crates/store/src/migrations/mod.rs`, and the next stage's version with `-next` (`0.N.0` gives `0.(N+1).0-next`, `0.10.0` gives `1.0.0-next`) in `Cargo.toml` and the workspace entries of `Cargo.lock`. `gate` and `report` need both on a push run. Out of scope: the image `bigbrotr-replay` (v0.4, with `serve --events`); `tests/load/Dockerfile` (a finding line on #669).

**Acceptance**
- [ ] The image of `tests/upgrade/next` prints the next stage's version with `-next`, and its `migrate` on empty engines of `compose.yaml` writes the ClickHouse ledger row with the sha256 of `tests/upgrade/probe.sql`, one version above the last file of `migrations/clickhouse/`: on the dev host in the PR, and in job `next` of the push run of the merge
- [ ] Differential: in job `test-dial`, the loopback step of `release-build` on the `-test-dial` image logs no `blocked-address` for `wss://loopback.bigbrotr.test`, where the release image logs it
- [ ] For each artefact N, with `COMMIT` the merge: `candidate "$(artefact N)"` of `tests/acceptance/lib.sh` passes; `docker run --rm "$IMAGE" --version` prints `bigbrotr $VERSION`; the digest in `IMAGE` equals the one of `docker buildx imagetools inspect` of its tag
- [ ] That push run takes under 600 s, start to end (`tests/acceptance/v0.1-ci.sh`); the next train run has neither job and a green `gate`
