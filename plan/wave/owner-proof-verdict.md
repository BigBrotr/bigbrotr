Title: Owner: each long-proof check that reads a live stack keeps its verdict for a later close, and the seed check reads 48 hours
Type: Task
Labels: needs-owner
Milestone: v0.3
Depends on: owner-proof-lib

**Goal.** A long proof judged on its commit C counts at a later close with its stack gone, by its kept verdict (`docs/EXIT.md#early-proofs`, "Verdicts"); `v1.0-seeds.sh` reads 48 hours (the owner, 2026-12-20).

**Context.** The checks of v1.0 rows 1 to 4, 9 to 12, 15, 17 and 18 read live containers and engines (`no_oom`, their SQL), which the next run or a new staging build takes away (`docs/spec/deploy.md#staging`). Rows 5 to 8 read reports that stay. The functions: #owner-proof-lib. Rows 4, 9, 10, 15 and 18 read the record of the 7-day run: the folder `/work/staging/run7d` (rows 4, 9, 10 and 15) or their own (row 18, `/work/staging/run-import`).

**Design.** Each script of these rows:
- its `start` mode calls `proof_clear` on its folder before it writes `RUN_START`;
- it calls `proof_kept` first, before it reads `RUN_START`, with REC and the paths of its row: REC is empty for its own run (rows 1 to 3, 11, 12 and 17); for rows 4, 9, 10, 15 and 18, `rec=$(proof_7d) || exit 1`;
- it writes its output to a file and calls `proof_keep` at its end with that file and the record it read: the `RUN_START` of its folder, or REC.

`v1.0-seeds.sh` (row 10) gets two modes:
- `window`, at the refresh: the criteria over the 48-hour window of the header (172,800 s); its verdict in `/work/staging/seeds/`, REC the start of that window;
- `days`, after the 7-day run: the criteria over its 7 days; its verdict in the run folder, REC by `proof_7d`.

Its check without a mode reads both verdicts for the list under test (path `config/`), and judges the dates and ranges of the list each time.

**Acceptance**
- [ ] Each script of rows 1 to 4, 9 to 12, 15, 17 and 18 calls `proof_kept` and `proof_keep`, and each with a `start` mode calls `proof_clear` in it
- [ ] `grep -l 2592000 tests/acceptance/v1.0-*.sh` prints nothing; `v1.0-seeds.sh window` and `v1.0-seeds.sh days` each keep a verdict, and the check without a mode passes on both with no stack up
