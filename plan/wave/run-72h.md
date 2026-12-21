Title: Run: 72 h on staging, 200 relays of five families, as soon as its code is in dev, passes EXIT v1.0 row 1
Type: Task
Milestone: v1.0
Locks: staging
Depends on: #639, #1760, #558, #651, #1259, #1385, proof-runs, owner-proof-verdict

Replaces: #917

**Goal.** `collect` ran 72 h on the staging stack on 200 relays (at least 5 software families, 5 NIP-77 relays with strfry and one other) as soon as the code that row 1 measures is in `dev`, and `v1.0-run72h.sh` passes on the commit of the run (`docs/EXIT.md#v1.0` row 1).

**Context.** `docs/EXIT.md#v1.0` row 1 holds every pass value. `docs/EXIT.md#early-proofs` (the owner, 2026-12-20): the run counts at v1.0 while no file of its paths (build, stack) changed since its commit; else it runs again, and only it; its check keeps its verdict, so a later close needs no stack ("Verdicts"). `docs/EXIT.md`, "Runs": the run replaces the soak on the staging stack (`/work/staging`, project `bigbrotr-staging`), `start` writes `RUN_START` and `RUN_COMMIT`, and a merge never stops a long run. The code it measures: the `open` and `read` rows of collect (#639), the refusal rule (#1760), the alert rules with `HistoryCreditZero` (#558), staging installed by the user's steps (#1259), the run check that runs to the end (#1385), the first seed list in the build (#651: `config/` is in its paths, and its pass of 6 h takes the stack). The `sessions` bytes per day also answer #955. The first plan of this run (#917) waited for the v0.5 close.

**Design.** The stack takes one run at a time: lock `staging` (`DECISIONS.md`, "Staging runs start as early as the code allows"). Deploy the newest green build of `dev` with the 200-relay configuration of v0.2 and the `memory` of its `bigbrotr.toml`, start `collect`, run `sh tests/acceptance/v1.0-run72h.sh start` under `tmux` or `systemd-run`, comment `Check after: <RUN_START + 72 h, UTC, as 2027-01-05T14:00Z> run=/work/staging/run72h`, label this issue `needs-time` and end. At the `due` line: `COMMIT=<RUN_COMMIT> sh tests/acceptance/v1.0-run72h.sh`; the label stays until the check ends. Each `HistoryCreditZero` gets its cause in the comment. A failure: one `correctness` issue per defect and `needs-time` removed; the run starts again on a build with the fixes. Out of scope: the fixes.

**Acceptance**
- [ ] `/work/staging/run72h/RUN_START` exists and `memory.tsv` covers 72 h of the build of `RUN_COMMIT`
- [ ] `COMMIT=<RUN_COMMIT> sh tests/acceptance/v1.0-run72h.sh` exits 0 and keeps its verdict: `docs/EXIT.md#v1.0` row 1 (72 h run on staging)
- [ ] A comment whose first line is `Proof: v1.0 row 1: ok commit=<RUN_COMMIT> judge=<judge>` gives each value of row 1 with its measured number, the reported shares per family, the `sessions` bytes per day and the cause of each `HistoryCreditZero`
