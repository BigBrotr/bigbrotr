Title: Owner: the restore drill takes the place of the staging stack: it stops that stack for its restore, runs on its cores, and ends when the close stops it
Type: Task
Labels: needs-owner
Milestone: v0.5
Depends on: owner-proof-verdict

**Goal.** While `v1.0-restore.sh` runs (`docs/EXIT.md#v1.0` row 9), its new install takes the place, the cores and the memory of the staging stack; the drill ends when its `RUN_START` goes, and each end starts staging again.

**Context.** `docs/EXIT.md`, "Runs". Today the new install (`install restore-v1.0`, project `acc-restore-v1-0`) runs beside staging, with no `cpuset`. The script reads the staging engines only up to `backup verify`. It works in the new install folder, which `cleanup` removes; in a removed folder Compose 5.8.1 exits 1 (`getwd`; the review of PR #1965). A close stops the drill by removing `/work/staging/run7d/RUN_START` (#close-stop). `run_alive`: #owner-proof-verdict.

**Design.**
- `lib.sh`, `install`: with `ACC_CPUSET` set, its `compose.override.yaml` gives every service of the build's `compose.yaml` that `cpuset`, in the one mapping of the service.
- `v1.0-restore.sh`, after `backup verify` and the checks of `BACKUP.json`:
  1. `ACC_CPUSET` is `HostConfig.CpusetCpus` of the staging collect container; `install restore-v1.0`; the new `bigbrotr.toml` gets the `memory` of the staging file;
  2. `stg() { (cd "$STAGING" && docker compose -p "$P" "$@"); }`; the `trap` of `cleanup`, which runs `stg start || echo "$name: start $P by hand" >&2` after its `down`; then `stg stop`;
  3. `alive() { run_alive "$RUN_LOG" "$start" || fail "the drill was stopped"; }` before the stop, before each `up` of the new install and in each wait loop.

A stop between `alive` and the next `up` leaves the new install up for at most 60 s.

**Acceptance**
- [ ] `tests/acceptance/run --self-test` passes with cases: the override that `install` writes for the `compose.yaml` of `dev` with `ACC_CPUSET=24-27` parses (`docker compose config`) and gives every service that `cpuset`; unset or empty, no service has one
- [ ] The same self-test, with a `docker` that logs its words, and first exits 1 when its working folder is gone (`[ -d "$PWD" ]`): `stop` of `bigbrotr-staging` comes after `backup verify` and before the first `up`; each exit after it (a failed step, a `RUN_START` removed or written again, the end) logs `down` of the new install, then `start` of `bigbrotr-staging`; an exit before the stop logs neither
- [ ] The same self-test: a staging folder with a space in its name gives the same log; a `start` that fails prints `start bigbrotr-staging by hand`
- [ ] The same self-test: the drill ends within one wait step after its `RUN_START` is removed, and the new `bigbrotr.toml` has the `memory` of the staging file
