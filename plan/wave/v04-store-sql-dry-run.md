Title: sql --dry-run prints what a query would read and does not run it
Type: Feature
Labels: critical
Milestone: v0.4
Lane: store, app

**Goal.** A reader learns the cost of a scan before the scan: the parts, rows and marks that the statement would read, beside the limits of `reader`.

**Context.** `docs/spec/api.md#sql-limits` ("The cost before the run"), `docs/spec/cli.md#sql`. Today a reader learns the size of a read from its last line or from a timeout after 600 s. `EXPLAIN ESTIMATE` runs for `reader` and does not run the statement; the engine evaluates the subqueries of the statement to choose the parts (measured on ClickHouse 26.8.59.11: the estimate took the 2.0 s of its subquery). The command and its text are in `crates/bigbrotr/` (lane app).

**Design.** `bigbrotr sql --dry-run "<query>"` sends `EXPLAIN ESTIMATE <query>` as `reader`, sums its rows per table, and prints: the tables, `parts`, `rows` and `marks`; the limits of `bb_reader` (`max_execution_time`, `max_memory_usage`, `max_result_bytes`); and one line when a scan view is read with no kind and no `created_at` range ("slow: add a kind and a created_at range"). `--json` prints `bigbrotr.sql/1` with `estimate` (`tables[]`, `rows`, `parts`, `marks`, and `subquery_rows`, the rows that the engine read to make the estimate) and no item. The statement is never run; its subqueries run under the limits of `bb_reader`. Ordinary cases: a lookup view (a few rows); a statement with a syntax error (`sql-failed`, exit 1); an `INSERT` (`sql-failed` from the engine); `--dry-run` with `--out` (refused, exit 2). Out of scope: an estimate for the resource reads (the query core has its own).

**Acceptance**
- [ ] `sql::dry_run_reads_no_row` (real engines): for `SELECT count() FROM bb.event` with and without a kind and a range, the printed rows equal the sum of the engine's `EXPLAIN ESTIMATE`, and `system.query_log` holds no statement of the run that read a table; for a statement with a subquery, `subquery_rows` equals the rows that `system.query_log` shows for the estimate, and the outer statement did not run
- [ ] `sql::dry_run_document`: `--json` prints `bigbrotr.sql/1` with `estimate` and no item, valid under the `sql` schema; the text prints the three limits of `bb_reader`
- [ ] `sql::dry_run_marks_a_scan`: a scan view with no kind and no range prints the "slow" line; the same query with both does not
- [ ] `sql::dry_run_refusals`: a syntax error exits 1 with `sql-failed`; `--dry-run --out x.csv` exits 2 and writes no file
