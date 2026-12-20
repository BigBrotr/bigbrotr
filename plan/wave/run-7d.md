Title: Run: 7 days on staging on every relay of the registry, with the census and the estimate check, as soon as their code is in dev
Type: Task
Milestone: v1.0
Locks: staging
Depends on: #558, #729, #732, #738, #744, #749, #753, #755, #1098, #1259, #1552, proof-runs

Replaces: #918

**Goal.** `collect` and the census ran 7 days on the staging stack on every relay of the registry as soon as the code that rows 2 to 4 measure is in `dev`, and `v1.0-run7d.sh` and `v1.0-estimate.sh` pass on the commit of the run (`docs/EXIT.md#v1.0` rows 2, 3 and 4).

**Context.** `docs/EXIT.md#v1.0` rows 2 (the 7-day run), 3 (the census in it) and 4 (the estimate check) hold the pass values. `docs/EXIT.md#early-proofs` (the owner, 2026-12-20): no proof must run on the final build; the run counts at v1.0 while no file of its paths (record, roles, stack) changed since its commit, else it runs again, and only it. `docs/spec/census.md#exit-tests`: this run sets the thresholds of the life cycle and the cadence. `docs/spec/security.md` (Outbound connections): `no_other_outbound` has its 7-day form here. The code: the census checks (#729, #732, #738, #749, #753, #1098), the audit whose sessions row 15 reads from this record (#755, #744), the alerts (#558), staging by the user's steps (#1259), the live oracle judge that fits in memory for 7 days (#1552). The record serves #run-restore, #run-audit, #run-import and #seeds-refresh. The first plan (#918) waited for the v0.10 close.

**Design.** Lock `staging`: one run at a time. The default installation (`relays = "discovered"`, the computed `memory`), the newest green build of `dev`; `sh tests/acceptance/v1.0-run7d.sh start` under `tmux` or `systemd-run` when `collect` starts; destination logging for `no_other_outbound` on the stack's network for the whole run; comment `Check after: <RUN_START + 7 days, UTC>`, label `needs-time`, end. After 7 days, both checks with `COMMIT=<RUN_COMMIT>`. A failure: one `correctness` issue per defect; the run starts again on a build with the fixes. Out of scope: the fixes.

**Acceptance**
- [ ] `COMMIT=<RUN_COMMIT> sh tests/acceptance/v1.0-run7d.sh` exits 0: `docs/EXIT.md#v1.0` row 2 (7-day run on staging) and row 3 (Census in the 7-day run)
- [ ] `COMMIT=<RUN_COMMIT> sh tests/acceptance/v1.0-estimate.sh` exits 0: `docs/EXIT.md#v1.0` row 4 (Estimate check)
- [ ] `no_other_outbound` over the 7 days: every destination is a relay, an alert URL or the backup target
- [ ] A comment whose first line is `Proof: v1.0 rows 2, 3, 4: ok commit=<RUN_COMMIT>` gives each value of rows 2 to 4 with its measured number, each fired alert with its cause, and the measured life-cycle and cadence values
