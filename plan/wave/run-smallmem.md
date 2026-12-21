Title: Run: 72 h on staging at the smallest memory, as soon as its code is in dev, passes EXIT v1.0 row 17
Type: Task
Milestone: v1.0
Locks: staging
Depends on: #558, #651, #668, #1259, proof-runs, owner-proof-verdict

Replaces: #947

**Goal.** `collect` ran 72 h on a staging stack at `memory = "6GB"` with `--relays seeds:20` as soon as the code that row 17 measures is in `dev`, and `v1.0-smallmem.sh` passes on the commit of the run (`docs/EXIT.md#v1.0` row 17).

**Context.** `docs/EXIT.md#v1.0` row 17 holds the pass values. `docs/spec/deploy.md#sizing`: `"6GB"` is the smallest supported memory. The code: the load test at 6 GB (#668), the seed list of `seeds:20` (#651), the alert rules (#558), staging by the user's steps (#1259). `docs/EXIT.md`, "Runs" (one staging stack up at a time during the build; `RUN_START`) and `#early-proofs` (the owner, 2026-12-20): the run counts at v1.0 while no file of its paths (build, stack) changed since its commit; else it runs again; its check keeps its verdict ("Verdicts"). The first plan (#947) waited for the v0.5 close.

**Design.** While a stage before v1.0 is open, the run takes the place of the soak stack: `docker compose -p bigbrotr-staging stop`. Then a stack of its own Compose project (`bigbrotr-staging-2`, `/work/staging-2`), installed as a user does: `init --yes --relays seeds:20` with `memory = "6GB"` in its `bigbrotr.toml`, the cgroup limits that `config env` writes, `cpuset: "24-27"` for every service in its `compose.override.yaml`, the newest green build of `dev`. In v1.0 it runs beside the staging stack on cores 8-15 and stops nothing. Then `sh tests/acceptance/v1.0-smallmem.sh start` under `tmux` or `systemd-run`, comment `Check after: <RUN_START + 72 h, UTC, as 2027-01-05T14:00Z> run=/work/staging-2/run-smallmem project=bigbrotr-staging-2`, label `needs-time`, end. At the `due` line: the check with `COMMIT=<RUN_COMMIT>`, then `docker compose -p bigbrotr-staging-2 down` and, when this run stopped it, `docker compose -p bigbrotr-staging start`. A failure: the same two commands, `needs-time` removed and one `correctness` issue per defect; the run starts again on a build with the fixes.

**Acceptance**
- [ ] The run folder holds `RUN_START` and 72 h of memory samples of the build of `RUN_COMMIT`, at `memory = "6GB"`
- [ ] Before v1.0: the comment with the `Check after:` line shows that `docker compose -p bigbrotr-staging ps -q` prints nothing and that each container of `bigbrotr-staging-2` has `HostConfig.CpusetCpus` `24-27`; after the check the soak stack runs again
- [ ] `COMMIT=<RUN_COMMIT> sh tests/acceptance/v1.0-smallmem.sh` exits 0 and keeps its verdict: `docs/EXIT.md#v1.0` row 17 (Smallest memory over 72 h)
- [ ] A comment whose first line is `Proof: v1.0 row 17: ok commit=<RUN_COMMIT> judge=<judge>` gives each value of row 17 with its measured number
