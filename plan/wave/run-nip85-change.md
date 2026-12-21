Title: Run: the NIP-85 daily change on staging, 3 runs in a row after the first, as soon as staging serves NIP-85 (EXIT v0.10 row 8)
Type: Task
Milestone: v0.10
Locks: staging
Depends on: #896, #651, proof-runs, owner-proof-verdict

**Goal.** As soon as staging runs the rank with NIP-85 served (#896), the signed assertions, deletions and bytes of 3 converged rank runs in a row after the first run of the view are measured on staging, and `v0.10-nip85-change.sh` reports them for the v0.10 close (`docs/EXIT.md#v0.10` row 8).

**Context.** `docs/EXIT.md#v0.10` row 8: reported, no pass value; the first run of a view signs the whole floor set and does not count; the numbers go into the close report and into `docs/spec/nip85.md` (Cost: "The daily change set is not measured"). The script: `tests/acceptance/v0.10-nip85-change.sh` (modes `start` and the report; run folder `/work/staging/nip85-change`; it needs `[rank] seeds` and `[rank.publish] enabled = true` on staging, which #896 sets). `docs/EXIT.md#early-proofs` (the owner, 2026-12-20): the runs start as soon as staging serves NIP-85, not at the close, and count while no file of the paths of row 8 (build, stack) changed since `RUN_COMMIT`; else they run again. Before this issue, #915 held these runs at the close.

**Design.** Lock `staging`: the runs observe the soak, so no other run may replace its build or its configuration meanwhile. On staging with the newest green build of `dev`: `sh tests/acceptance/v0.10-nip85-change.sh start` under `tmux` or `systemd-run`; comment `Check after: <RUN_START + 4 days, UTC, as 2027-01-05T14:00Z> run=/work/staging/nip85-change` (one rank run per closed day, the first does not count), label `needs-time`, end. At the `due` line: the report with `COMMIT=<RUN_COMMIT>`; a failure removes `needs-time`. Out of scope: fixes (a `correctness` issue each); the signing code; the plan PR that writes the numbers into `docs/spec/nip85.md` (#915, box 3).

**Acceptance**
- [ ] `/work/staging/nip85-change/nip85.tsv` holds 3 measured runs in a row of one view after its first run
- [ ] `COMMIT=<RUN_COMMIT> sh tests/acceptance/v0.10-nip85-change.sh` exits 0: `docs/EXIT.md#v0.10` row 8 (NIP-85 daily change on staging)
- [ ] A comment whose first line is `Proof: v0.10 row 8: ok commit=<RUN_COMMIT>` gives, per run, the signed assertions, the deletions and their bytes
