Title: Each push run of dev uploads the candidate builds candidate, candidate-test-dial and candidate-next, each image pinned by digest
Type: Feature
Labels: critical
Milestone: v0.3
Lane: deploy
Locks: ci
Depends on: #565, v03-store-schema-pre-backup-tag, #615, #622, #625, #637, #638

**Goal.** Each push run of `dev` uploads `candidate`, `candidate-test-dial` and `candidate-next` (`docs/spec/code.md#artefacts`) and pushes `dev-<sha>-test-dial` and `dev-<sha>-next`, for `artefact` of `tests/acceptance/lib.sh`.

**Context.** The scripts of `docs/EXIT.md#v0.3` rows 3, 4, 5, 6 and 15 call `candidate`, row 3 also `candidate-next`; #638 and #622 leave their row boxes (3 and 15) to this issue. #v03-store-schema-pre-backup-tag gives `-next` the backup tag of `upgrade`. The numbers: `DECISIONS.md`, "The candidate builds".

**Design.** `crates/bigbrotr/src/deploy/release-files` writes `compose.yaml` and `SHA256SUMS` from an image digest and a version, for `release.yml` (#565) and `ci.yml`. `candidate`: in `release-build`, after the push of `dev-<sha>`. Two jobs beside it, push runs only, each a build of the root `Dockerfile` with a new argument `FEATURES` (empty in every other build): `test-dial` (`bigbrotr-net/test-dial`) and `next`, from `tests/upgrade/next`: a copy of the checkout with `tests/upgrade/probe.sql` (`-- online`, one empty table) as the next file of `migrations/clickhouse/` and of `CLICKHOUSE` in `crates/store/src/migrations/mod.rs`, and the next stage's version with `-next` (`0.N.0` gives `0.(N+1).0-next`, `0.10.0` gives `1.0.0-next`) in `Cargo.toml` and the workspace entries of `Cargo.lock`. `report` needs both; `gate` keeps its needs (self-test of `tools/merge-train`), and a failed job still makes the run red. Out of scope: the image `bigbrotr-replay` (v0.4, with `serve --events`); `tests/load/Dockerfile` (a finding line on #669).

**Acceptance**
- [ ] `deploy::next_context`: the folder of `tests/upgrade/next` ends `CLICKHOUSE` and `migrations/clickhouse/` with the probe, with the next version in `Cargo.toml` and each workspace entry of `Cargo.lock`. Its image prints that version, and its `migrate` on empty engines writes the ledger row with the sha256 of `tests/upgrade/probe.sql`, one above the last file: on the dev host, and as steps of job `next` (no `#[ignore]` test: `release-build` runs those on the release image)
- [ ] `deploy::image_inputs_are_pinned` finds the hostile `ARG FEATURES=bigbrotr-net/test-dial`. Differential: in job `test-dial` the loopback step of `release-build` on its image logs no `blocked-address` for `wss://loopback.bigbrotr.test`, where the release image logs it
- [ ] For each artefact N, with `COMMIT` the merge: `candidate "$(artefact N)"` of `tests/acceptance/lib.sh` passes; `docker run --rm "$IMAGE" --version` prints `bigbrotr $VERSION`; the digest in `IMAGE` equals that of `docker buildx imagetools inspect` of its tag
- [ ] In the push run of the merge each new job spends less time after its build step than `release-build`, the write of `candidate` under 15 s; the next train run has neither job and a green `gate`
- [ ] Rows 3 and 15: `tests/acceptance/v0.3-upgrade.sh` and `tests/acceptance/v0.3-alerts.sh` pass with `COMMIT` the merge
