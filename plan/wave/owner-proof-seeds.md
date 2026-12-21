Title: Owner: the seed check reads 48 hours at the refresh and keeps the counts of that window as a report, and checks the 7 days of the run with a kept verdict
Type: Task
Labels: needs-owner
Milestone: v0.5
Depends on: owner-proof-verdict

**Goal.** `v1.0-seeds.sh` (`docs/EXIT.md#v1.0` row 10) judges the list of v1.0 over a 48-hour window at the refresh and over the 7 days of the run (the owner, 2026-12-20), and a later close judges both with no stack up.

**Context.** `docs/EXIT.md#early-proofs`, "The seed list" and "Verdicts". The 48 hours of soak that the refresh reads are gone at the close, and no `Run:` issue holds the refresh (#seeds-refresh), so no `rerun` sees a change of its judge: its counts stay as a file that each judge reads again, as the reports of rows 5 to 8. The 7 days are part of the run of row 2 (#run-7d), whose `Proof:` line names row 10, so `rerun` sees them. The window of 2,592,000 s (30 days) goes. Milestone v0.5: the 7-day run waits for it, and for the live oracle judge of 7 days (#1552, the owner's too).

**Design.** Two modes:
- `window`, at the refresh: the counts of each seed over the window of the header of `config/seeds.txt` (172,800 s) to `/work/staging/seeds/window.tsv`, with the commit under test; each check judges the criteria from it again; it counts while `config/` and `v1.0-seeds.sh` did not change since that commit;
- `days`, after the 7-day run: the criteria over its 7 days, its verdict in `/work/staging/run7d` by `proof_keep`, REC by `proof_7d`.

The check without a mode reads `window.tsv` and the `days` verdict for the list under test, and judges the dates and the ranges of the list each time.

**Acceptance**
- [ ] `tests/acceptance/run --self-test` passes with cases on a fake `window.tsv` and commits of `dev`: judged again after a change of `oracle/` or `lib.sh`; refused after a change of `config/` or of `v1.0-seeds.sh`
- [ ] `grep -l 2592000 tests/acceptance/v1.0-*.sh` prints nothing; the check without a mode passes on a `window.tsv` and a `days` verdict with no stack up
