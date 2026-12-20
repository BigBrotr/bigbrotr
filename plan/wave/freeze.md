Title: Freeze: the logical and physical hashes pass on the tag, and rows 1 to 8 ran on that DDL by the check of the early proofs
Type: Task
Milestone: v1.0
Locks: plan
Depends on: run-72h, run-7d, run-scale, run-density, run-multimonth, owner-target-disks

Replaces: #922

**Goal.** The logical model and the physical layout freeze at the v1.0 tag: `schema::tables_match_data_md` and `schema::frozen_ddl_hash` pass on the candidate with the hashes pinned at the v0.2 and v0.3 closes or by a later plan PR, rows 1 to 8 of `docs/EXIT.md#v1.0` ran on that DDL, and `v1.0-freeze.sh` passes (row 16).

**Context.** `docs/EXIT.md#v1.0` row 16 (Freeze). `docs/EXIT.md#early-proofs` (the owner, 2026-12-20): a run counts when no file of `migrations/` changed from its commit to the candidate, by the check there, which leaves out the commit of the fold of the v0.10 close (`docs/spec/data.md#fold`: its `schema::fold_equals_chain` proves that the folded files build the catalog of the chain). `docs/spec/data.md#freeze`, `docs/ARCHITECTURE.md#what-freezes` (from the tag a change needs a migration that keeps data), `docs/spec/code.md#migrations` (the two pinned SHA-256 values; only a plan PR changes them). The studies that inform the layout (#523, #526, #524, #950, #955, #957) answered before this issue or changed nothing. The first plan (#922) ran every proof made before the fold again.

**Design.** For each run of rows 1 to 8 (#run-72h, #run-7d, #run-scale, #run-density, #run-multimonth, #owner-target-disks, and the 7-day record that rows 3 and 4 read), take the commit of its `Proof:` line and apply the check of the early proofs with the paths `migrations/`; a run that fails it runs again before the freeze. Then one plan PR "Plan decision: freeze at v1.0": a `DECISIONS.md` row that names both pinned values, the candidate commit and the run commits; `docs/ARCHITECTURE.md` and `docs/spec/data.md#freeze` say "frozen" in place of "frozen at the v1.0 tag" where the tag is the fact. Out of scope: any change of a settled item (it needs its own plan PR and new runs).

**Acceptance**
- [ ] `schema::tables_match_data_md` and `schema::frozen_ddl_hash` pass in `tools/gate full` on the candidate commit with the pinned values unchanged since their last plan PR
- [ ] A comment here lists rows 1 to 8, each with its run commit and the empty output of the check of the early proofs over `migrations/` to the candidate
- [ ] `sh tests/acceptance/v1.0-freeze.sh` exits 0: `docs/EXIT.md#v1.0` row 16 (Freeze)
- [ ] The plan PR "Plan decision: freeze at v1.0" is merged with its `DECISIONS.md` row
