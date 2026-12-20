Title: Run: the size data set, the 7-day record topped up to 1 G events, imports at size and A01 to A08 equal DuckDB on its folder
Type: Task
Milestone: v1.0
Lane: gates
Locks: staging
Depends on: run-7d, run-restore, run-audit, #704, #714

Replaces: #946

**Goal.** The size data set of v1.0 is made as soon as the 7-day run ends (its record topped up to at least 1 G events by the event generator), exported as one folder, imported into an empty installation, and `v1.0-import.sh` passes (`docs/EXIT.md#v1.0` row 18).

**Context.** `docs/spec/flow.md#size-data-set`: part 1 is the record of staging after `docs/EXIT.md#v1.0` row 2 (#run-7d); part 2 is generated events (`docs/spec/flow.md#event-generator`), imported with `import jsonl <file> --source generator`, so they carry the `src` of that import and never count as local observations; then `export` writes one folder. Row 18: the folder imported with `import export` into an empty installation; A01 to A08 give in ClickHouse the numbers that DuckDB gives on the folder with its `views.sql`; the counts equal the manifest; reported: the events of each part, the size of the set `S` of A05, the import time and the peak disk. `docs/spec/api.md#reference-analyses`. The code: import (#704), export and import between two installations (#714). `docs/EXIT.md#early-proofs` (the owner, 2026-12-20): the import counts at v1.0 while no file of its paths (build, stack, `crates/replay/`) changed since `RUN_COMMIT` and its part 1 is the record of the run of row 2 that counts (the same `RUN_START`, "Verdicts"); else it runs again on the record of a newer 7-day run. The first plan (#946) waited for the v0.4 close.

**Design.** Lock `staging`, after the restore drill and the audit, which read the record without the generated events. After row 2: generate `1 G − part 1` events with a recorded seed, `bigbrotr import jsonl <file> --source generator`, then `bigbrotr export` to a folder under `/work/scratch`. On a fresh stack: `sh tests/acceptance/v1.0-import.sh start`, then the check with `COMMIT=<RUN_COMMIT>`; `duckdb -init <folder>/views.sql` runs A01 to A08, and ClickHouse runs them. The folder and the generated file are deleted after the run; the seed and the counts stay in the comment.

**Acceptance**
- [ ] The folder's `sha256sum -c SHA256SUMS` passes and its `MANIFEST.json` event count is at least 1,000,000,000, with part 1 and part 2 counted apart
- [ ] `COMMIT=<RUN_COMMIT> sh tests/acceptance/v1.0-import.sh` exits 0 and keeps its verdict: `docs/EXIT.md#v1.0` row 18 (Import at size)
- [ ] A comment whose first line is `Proof: v1.0 row 18: ok commit=<RUN_COMMIT> judge=<judge>` gives the two parts with their counts and the seed, the A01 to A08 numbers on both sides, the size of `S`, the import time and the peak disk
