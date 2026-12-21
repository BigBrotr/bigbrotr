Title: Run: the size data set, the 7-day record topped up to 1 G events, imports at size and A01 to A08 equal DuckDB on its folder
Type: Task
Milestone: v1.0
Lane: gates
Locks: staging
Depends on: run-7d, run-restore, run-audit, #704, #714

Replaces: #946

**Goal.** The size data set of v1.0 is made as soon as the 7-day run ends (its record topped up to at least 1 G events by the generator), exported as one folder, imported into an empty installation, and `v1.0-import.sh` passes (`docs/EXIT.md#v1.0` row 18).

**Context.** `docs/spec/flow.md#size-data-set`: part 1 is the record of staging after row 2 (#run-7d), part 2 generated events. `docs/EXIT.md#v1.0` row 18 holds the pass values. `docs/EXIT.md#early-proofs`: the import counts while no file of its paths (build, stack, `crates/replay/`) changed since `RUN_COMMIT` and its part 1 is the record of the run of row 2 that counts; else it runs again.

**Design.** When no container of `bigbrotr-import` runs, what an earlier import left goes first: `docker compose -p bigbrotr-import down -v`, `/work/staging/import`, the generated file. While a `multimonth` job is queued or runs (`tools/longrun status`; `/work` would fill): comment `Check after: <now + 24 h>`, label `needs-time`, end.
1. On staging: generate `1 G − part 1` events with a recorded seed, `bigbrotr import jsonl <file> --source generator`, then `bigbrotr export`.
2. `docker compose -p bigbrotr-staging stop`. The empty installation in `/work/staging/import`: `init --yes`, `COMPOSE_PROJECT_NAME=bigbrotr-import` in its `.env`, the `cpuset` of the staging stack for every service in its `compose.override.yaml`, at most the `memory` of staging, collect not started; the export folder moves to its `size-export`.
3. `sh tests/acceptance/v1.0-import.sh start` under `tmux`; comment `Check after: <now + 12 h, UTC, as 2027-01-05T14:00Z> run=/work/staging/run-import project=bigbrotr-import`, label `needs-time`, end.
4. At the `due` line (still running: a newer `Check after:` line, end): the check with `COMMIT=<RUN_COMMIT>`. Then the removal above, and `docker compose -p bigbrotr-staging start`. A failure: `down -v` and that `start`, `needs-time` removed and one `correctness` issue per defect.

**Acceptance**
- [ ] The folder's `sha256sum -c SHA256SUMS` passes and its `MANIFEST.json` event count is at least 1,000,000,000, with part 1 and part 2 counted apart
- [ ] The comment of step 3 shows no running container of `bigbrotr-staging` and the `HostConfig.CpusetCpus` of each container of `bigbrotr-import`; after the check the staging stack runs again
- [ ] `COMMIT=<RUN_COMMIT> sh tests/acceptance/v1.0-import.sh` exits 0 and keeps its verdict: `docs/EXIT.md#v1.0` row 18
- [ ] A comment whose first line is `Proof: v1.0 row 18: ok commit=<RUN_COMMIT> judge=<judge>` gives the two parts with their counts and the seed, the A01 to A08 numbers on both sides, the size of `S`, the import time and the peak disk
