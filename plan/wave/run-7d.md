Title: Run: 7 days on staging on every relay of the registry, with the census, the estimate check and the seed list over its days, as soon as their code is in dev
Type: Task
Milestone: v1.0
Locks: staging
Depends on: #558, #651, #704, #714, #729, #732, #738, #744, #749, #753, #755, #759, #1098, #1259, #1552, proof-runs, owner-proof-seeds

Replaces: #918

**Goal.** `collect` and the census ran 7 days on the staging stack on every relay of the registry as soon as the code that rows 2 to 4 measure is in `dev`, `v1.0-run7d.sh` and `v1.0-estimate.sh` pass on the commit of the run and keep their verdicts, and the seed list of that build is checked over the 7 days (`docs/EXIT.md#v1.0` rows 2, 3, 4 and the days of row 10).

**Context.** `docs/EXIT.md#v1.0` rows 2, 3, 4 and 10. `docs/EXIT.md#early-proofs` (the owner, 2026-12-20): no final build; the run counts while no file of its paths (build, stack) changed since its commit, else it runs again; "Verdicts". `docs/spec/census.md#exit-tests`: it sets the life-cycle thresholds and cadence. `docs/spec/security.md` (Outbound connections): the 7-day form of `no_other_outbound`. The code: the census checks (#729, #732, #738, #749, #753, #1098), the audit (#755, #744), the alerts (#558), staging (#1259), the first seed list (#651), the live oracle judge for 7 days (#1552), and the code of the readers of its record, so they start when it ends (#759, #704, #714). The record stays for #run-restore, #run-audit and #run-import: the lock `staging` passes to them (#staging-lock).

**Design.** Lock `staging`. The default installation (`relays = "discovered"`, the computed `memory`), the newest green build of `dev`; `sh tests/acceptance/v1.0-run7d.sh start` under `tmux` or `systemd-run` when `collect` starts; destination logging for `no_other_outbound` for the whole run; comment `Check after: <RUN_START + 7 days, UTC, as 2027-01-05T14:00Z> run=/work/staging/run7d`, label `needs-time`, end. At the `due` line, with `COMMIT=<RUN_COMMIT>`: both checks, then `v1.0-seeds.sh days`. A failure: one `correctness` issue per defect and `needs-time` removed; the run starts again on a build with the fixes. The list of v1.0 comes from #seeds-refresh.

**Acceptance**
- [ ] `COMMIT=<RUN_COMMIT> sh tests/acceptance/v1.0-run7d.sh` exits 0 and keeps its verdict: `docs/EXIT.md#v1.0` rows 2 and 3
- [ ] `COMMIT=<RUN_COMMIT> sh tests/acceptance/v1.0-estimate.sh` exits 0 and keeps its verdict: `docs/EXIT.md#v1.0` row 4
- [ ] `COMMIT=<RUN_COMMIT> sh tests/acceptance/v1.0-seeds.sh days` kept its verdict in the run folder; each seed that missed a criterion is in the comment
- [ ] `no_other_outbound` over the 7 days: every destination is a relay, an alert URL or the backup target
- [ ] A comment whose first line is `Proof: v1.0 rows 2, 3, 4, 10: ok commit=<RUN_COMMIT> judge=<judge>` gives each value of rows 2 to 4 with its measured number, each fired alert with its cause, and the life-cycle and cadence values
