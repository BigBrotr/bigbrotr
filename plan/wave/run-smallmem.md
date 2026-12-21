Title: Run: 72 h on staging at the smallest memory, as soon as its code is in dev, passes EXIT v1.0 row 17
Type: Task
Milestone: v1.0
Locks: staging
Depends on: #558, #651, #668, #1259, proof-runs, owner-proof-verdict

Replaces: #947

**Goal.** `collect` ran 72 h on a staging stack at `memory = "6GB"` with `--relays seeds:20` as soon as the code that row 17 measures is in `dev`, and `v1.0-smallmem.sh` passes on the commit of the run (`docs/EXIT.md#v1.0` row 17).

**Context.** `docs/EXIT.md#v1.0` row 17: `oom_kill` 0; collector memory, last hour at most 1.1 × hour 3 (start value); invariants 0; no `InsertRejected`. `docs/spec/deploy.md#sizing`: `"6GB"` is the smallest supported memory; its fast row is `docs/EXIT.md#v0.3` row 14 on replay (#668). `docs/spec/flow.md#load-test`. The code: the load test at 6 GB (#668), the seed list of `seeds:20` (#651), the alert rules (#558), staging by the user's steps (#1259). `docs/EXIT.md`, "Runs" (a staging stack, `RUN_START`) and `docs/EXIT.md#early-proofs` (the owner, 2026-12-20): the run counts at v1.0 while no file of its paths (build, stack) changed since its commit; else it runs again, and only it; its check keeps its verdict ("Verdicts"). The first plan (#947) waited for the v0.5 close.

**Design.** Lock `staging`: during the build one staging stack runs (cores 24-27), so this run takes it in turn with the other runs. A stack of its own Compose project (`bigbrotr-staging-2`), installed as a user does: `init --yes --relays seeds:20` with `memory = "6GB"` in its `bigbrotr.toml`, the cgroup limits that `config env` writes, the newest green build of `dev`; then `sh tests/acceptance/v1.0-smallmem.sh start` under `tmux` or `systemd-run`, comment `Check after: <RUN_START + 72 h, UTC> run=/work/staging-2/run-smallmem`, label `needs-time`, end; after 72 h the check with `COMMIT=<RUN_COMMIT>`, then `docker compose -p bigbrotr-staging-2 down`. A failure: one `correctness` issue per defect; the run starts again on a build with the fixes. Out of scope: the fixes.

**Acceptance**
- [ ] The run folder holds `RUN_START` and 72 h of memory samples of the build of `RUN_COMMIT`, at `memory = "6GB"`
- [ ] `COMMIT=<RUN_COMMIT> sh tests/acceptance/v1.0-smallmem.sh` exits 0 and keeps its verdict: `docs/EXIT.md#v1.0` row 17 (Smallest memory over 72 h)
- [ ] A comment whose first line is `Proof: v1.0 row 17: ok commit=<RUN_COMMIT> judge=<judge>` gives each value of row 17 with its measured number
