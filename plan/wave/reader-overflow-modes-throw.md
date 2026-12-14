Title: A reader query that reaches a limit fails with an error, never a short answer: bb_reader pins every overflow mode to 'throw'
Type: Task
Labels: critical
Milestone: v0.3
Lane: store-schema
Depends on: #627

**Goal.** Every `*_overflow_mode` setting of the profile `bb_reader` is `'throw'` with `CONST`, so no `reader` query gets a short answer that looks complete.

**Context.** Owner decision of 2026-12-15. Contract and measurements: `docs/spec/api.md#overflow` (the 11 settings, the short answers without the pins, the refusals with them, the HTTP exception block, the open session). #627 (PR #1332) creates `bb_reader` with `readonly = 2` and no mode pinned: `reader` can set `timeout_overflow_mode = 'break'` and gets a partial `count()` with no error.

**Design.** A new ClickHouse migration after `NNNN_reader` (`data.md#migrations`: a merged file is never edited) adds the 11 pins in one `ALTER SETTINGS PROFILE bb_reader ADD SETTINGS ...` (measured on 26.8.59: safe to run again, the other settings stay). The test `reader_limits_never_break` (`crates/store/tests/schema/`) runs as the real `reader` through the store's ClickHouse client. Its truth is the engine, not the migration: the modes come from `system.settings` (name ends in `_overflow_mode`), the exact answers from `admin`.

Cases:
- Hostile: each mode set to `'break'` (`'any'` for `group_by_overflow_mode`) in a `SETTINGS` clause, a session `SET` and an HTTP URL parameter fails with `SETTING_CONSTRAINT_VIOLATION`; `'throw'` runs.
- Race: n/a for the test. A session open across the migration keeps a mode it set before (measured, `api.md#overflow`); `reader` and its pins both land in v0.3, so no tag has that window. The PR says so.
- Restricted, the query at the limit: under `max_result_rows = N`, N rows return whole, equal to `admin`'s answer; N + 1 rows fail with `TOO_MANY_ROWS_OR_BYTES` and the call returns no row, also when the limit is passed after the first block was sent (N = 3,000,000: a `200` response with the exception block).

Out of scope: `bb_public` (v0.6, its own migration, `api.md#sql-limits`); how `bigbrotr sql` prints an error.

**Acceptance**
- [ ] `schema::reader_limits_never_break`, hostile: every mode of `system.settings` is refused in the three forms above, and `SHOW CREATE SETTINGS PROFILE bb_reader` pins each one by SQL
- [ ] `schema::reader_limits_never_break`, restricted: N rows whole, N + 1 rows an error and no row, in one block and after the first block; `max_rows_to_read` and `max_execution_time = 1` over the limit fail with `TOO_MANY_ROWS` and `TIMEOUT_EXCEEDED`
- [ ] Mutant, run by hand and named in the PR: the migration with one pin left out turns the test red
