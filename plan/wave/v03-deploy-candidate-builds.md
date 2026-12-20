Title: Each push run of dev uploads the candidate builds candidate, candidate-test-dial and candidate-next, each image pinned by digest
Type: Feature
Labels: critical
Milestone: v0.3
Lane: deploy
Locks: ci
Depends on: #565, v03-store-schema-pre-backup-tag

**Goal.** Each push run of `dev` uploads `candidate`, `candidate-test-dial` and `candidate-next` (`docs/spec/code.md#artefacts`) and pushes `dev-<sha>-test-dial` and `dev-<sha>-next`.

**Context.** The scripts of `docs/EXIT.md#v0.3` rows 3, 4, 5, 6 and 15 call `candidate`, row 3 also `candidate-next`. #v03-store-schema-pre-backup-tag gives `-next` the backup tag of `upgrade`. The numbers: `DECISIONS.md`, "The candidate builds". `ci.yml` runs on a push only for `dev` (#1198): this PR proves its boxes on the dev host; the issue that waits for it proves the push runs and rows 3 and 15.

**Design.** `crates/bigbrotr/src/deploy/release-files` writes `compose.yaml` and `SHA256SUMS` from an image digest and a version, for `release.yml` (#565) and `ci.yml`. `candidate`: in `release-build`, after the push of `dev-<sha>`. Two jobs beside it, push runs only, each a build of the root `Dockerfile` with a new argument `FEATURES` (empty in every other build): `test-dial` (`bigbrotr-net/test-dial`) and `next`, from `tests/upgrade/next`: a copy of the checkout with `tests/upgrade/probe.sql` (`-- online`, one empty table) as the next file of `migrations/clickhouse/` and of `CLICKHOUSE` in `crates/store/src/migrations/mod.rs`, and the next stage's version with `-next` (`0.N.0` gives `0.(N+1).0-next`, `0.10.0` gives `1.0.0-next`) in `Cargo.toml` and the workspace entries of `Cargo.lock`. `report` needs both; `gate` keeps its needs (self-test of `tools/merge-train`), and a failed job still makes the run red. Out of scope: the image `bigbrotr-replay` (v0.4); `tests/load/Dockerfile` (a finding line on #669).

**Acceptance**
- [ ] `deploy::next_context`: the folder of `tests/upgrade/next` ends `CLICKHOUSE` and `migrations/clickhouse/` with the probe, with the next version in `Cargo.toml` and each workspace entry of `Cargo.lock`. On the dev host its image prints that version, and its `migrate` on an empty test database writes the ledger row with the sha256 of `tests/upgrade/probe.sql`, one above the last file; job `next` has both steps (no `#[ignore]` test: `release-build` runs those on the release image)
- [ ] `deploy::image_inputs_are_pinned` finds the hostile `ARG FEATURES=bigbrotr-net/test-dial`. Differential, on the dev host: the loopback step of `release-build` logs no `blocked-address` for `wss://loopback.bigbrotr.test` on an image built with that argument, and logs it on one built with none; job `test-dial` has that step
- [ ] `deploy::candidate_files`: the folder that `release-files` writes from a digest and a version (one with `-next` too) passes `candidate DIR` of `tests/acceptance/lib.sh`, which gives `IMAGE` pinned by that digest and that `VERSION`; hostile: one changed byte of `compose.yaml` fails it
- [ ] `deploy::candidate_jobs` reads `ci.yml`: jobs `test-dial` and `next` run only in a push run, `report` needs both and `gate` neither; `tools/merge-train --self-test` passes
