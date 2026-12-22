Title: sql --dry-run prints what a query would read and runs nothing
Type: Feature
Labels: critical
Milestone: v0.4
Lane: store

**Goal.** A reader learns the cost of a scan before the scan: the parts, rows and marks that the statement would read, beside the limits of `reader`.

**Context.** `docs/spec/api.md#sql-limits` ("The cost before the run"), `docs/spec/cli.md#sql`. A scan view reads everything it covers (`docs/spec/data.md#views`), and today a reader learns the size of a read from its last line ("read 1,430,000 rows, 41 MB") or from a timeout after 600 s. `EXPLAIN ESTIMATE` runs for `reader` and reads no table. `sql` already asks the engine for the canonical text of the statement before it runs it (`formatQueryOrNull`).

**Design.** `bigbrotr sql --dry-run "<query>"` sends `EXPLAIN ESTIMATE <query>` as `reader`, sums its rows per table, and prints: the tables, `parts`, `rows` and `marks`; the limits of `bb_reader` (`max_execution_time`, `max_memory_usage`, `max_result_bytes`); and one line when a scan view is read with no kind and no `created_at` range ("slow: add a kind and a created_at range"). `--json` prints `bigbrotr.sql/1` with `estimate` (`tables[]`, `rows`, `parts`, `marks`) and no item. The statement is never run. A statement that `sql` refuses today (a `FORMAT` clause, no result set) is refused the same way. Ordinary cases: a lookup view (a few rows); a statement with a syntax error (`sql-failed`, exit 1); an `INSERT` (`sql-failed` from the engine); `--dry-run` with `--out` (refused, exit 2). Out of scope: an estimate for the resource reads (the query core has its own).

**Acceptance**
- [ ] `sql::dry_run_reads_no_row` (real engines): for `SELECT count() FROM bb.event` with and without a kind and a range, the printed rows equal the sum of the engine's `EXPLAIN ESTIMATE`, and `system.query_log` holds no statement of the run that read a table
- [ ] `sql::dry_run_document`: `--json` prints `bigbrotr.sql/1` with `estimate` and no item, valid under the `sql` schema; the text prints the three limits of `bb_reader`
- [ ] `sql::dry_run_marks_a_scan`: a scan view with no kind and no range prints the "slow" line; the same query with both does not
- [ ] `sql::dry_run_refusals`: a syntax error exits 1 with `sql-failed`; `--dry-run --out x.csv` exits 2 and writes no file
