Title: Owner: the restore drill takes the place of the staging stack: it stops that stack for its restore, runs on its cores, and ends when the close stops it
Type: Task
Labels: needs-owner
Milestone: v0.5
Depends on: owner-proof-verdict

**Goal.** While `v1.0-restore.sh` runs (`docs/EXIT.md#v1.0` row 9), one staging stack is up at a time: the new install runs in place of the staging stack, on its cores and with its memory, and the drill ends when its `RUN_START` goes.

**Context.** `docs/EXIT.md`, "Runs". Today the script starts its new install (`install restore-v1.0`: `$ACC_WORK/restore-v1.0`, project `acc-restore-v1-0`) beside staging, with no `cpuset`, for up to 24 h of gap wait; the host budget counts one staging stack and has 515,038 KB free in its tightest row (the review of PR #1965). The script reads the staging engines only up to `backup verify`; the restore reads the `file://` target. A close stops the drill by `rm -f /work/staging/run7d/RUN_START` and `docker compose -p acc-restore-v1-0 down` (#close-stop). `run_alive`: #owner-proof-verdict.

**Design.**
- `lib.sh`, `install`: with `ACC_CPUSET` set, the `compose.override.yaml` it writes gives every service of the build's `compose.yaml` that `cpuset`, in the one mapping of the service (two mappings of one service are a YAML error).
- `v1.0-restore.sh`, after `backup verify` and the checks of `BACKUP.json`:
  1. `ACC_CPUSET` is `HostConfig.CpusetCpus` of the staging collect container; `install restore-v1.0`; the new `bigbrotr.toml` gets the `memory` of the staging file;
  2. the `trap` of `cleanup`, which now ends with `docker compose -p "$P" start`; then `docker compose -p "$P" stop`;
  3. `alive() { run_alive "$RUN_LOG" "$start" || fail "the 7-day RUN_START is gone: the drill was stopped"; }` before the stop, before each `docker compose up` of the new install and in each wait loop.

A stop between `alive` and the next `up` leaves the new install up for at most one wait step (60 s).

**Acceptance**
- [ ] `tests/acceptance/run --self-test` passes with cases: the override that `install` writes for the `compose.yaml` of `dev` with `ACC_CPUSET=24-27` parses (`docker compose config`) and gives every service that `cpuset`; unset or empty, no service has one
- [ ] The same self-test, with a `docker` that only logs its words: `stop` of `bigbrotr-staging` comes after `backup verify` and before the first `up` of the new install; each exit after it (a failed step, a `RUN_START` removed or written again, the end) logs `down` of the new install, then `start` of `bigbrotr-staging`; an exit before the stop logs neither
- [ ] The same self-test: the drill ends within one wait step after its `RUN_START` is removed, and the new `bigbrotr.toml` has the `memory` of the staging file
