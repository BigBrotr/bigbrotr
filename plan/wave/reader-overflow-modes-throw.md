Title: A reader query that reaches a limit fails with an error, never a short answer: the profile bb_reader_modes pins every overflow mode to 'throw'
Type: Task
Labels: critical
Milestone: v0.3
Lane: store-schema
Depends on: #627

**Goal.** Every `*_overflow_mode` setting of `reader` is `'throw'` with `CONST`, in a profile that no run of `NNNN_reader` removes, so no `reader` query gets a short answer that looks complete.

**Context.** Owner decision of 2026-12-15. Contract, SQL and measurements: `docs/spec/api.md#overflow`. `0006_reader.sql` of #627 (PR #1332) sets the whole of `bb_reader` at each run, and each `TempDb::new()` runs it on the global profile (`code.md#isolation`), so pins added to `bb_reader` go away.

**Design.** A migration `NNNN_reader_modes` after `NNNN_reader` with the SQL of `api.md#sql-limits`: the profile `bb_reader_modes` with the 11 pins, then `ALTER USER reader SETTINGS PROFILE 'bb_reader', PROFILE 'bb_reader_modes'`. No `INHERIT` (a run of `NNNN_reader` removes it). The test `reader_limits_never_break` (`crates/store/tests/schema/`) runs as `reader` through the store's client. Truth is the engine: the modes from `system.settings`, the pins from `system.settings_profile_elements` of the profiles of `SHOW CREATE USER reader`, the exact answers from `admin`.

Cases:
- Hostile: each mode set to `'break'` (`'any'` for `group_by_overflow_mode`) in a `SETTINGS` clause, a session `SET`, an HTTP URL parameter, and after `SET profile = 'default'`, fails with `SETTING_CONSTRAINT_VIOLATION`; `'throw'` runs.
- Race: the test is the race: other databases migrate during it, so both files run again beside it. The test starts 4 `TempDb::new()` and repeats its probes until they end; no probe passes (measured: pins in `bb_reader` 1,277 of 5,000 through, `bb_reader_modes` 0 of 15,000).
- Restricted, the query at the limit: under `max_result_rows = N`, N rows return whole, equal to `admin`'s answer; N + 1 rows fail with `TOO_MANY_ROWS_OR_BYTES` and the call returns no row, also after the first block (N = 3,000,000: a `200` with the exception block).

Out of scope: `bb_public` (v0.6, its pins are in its one profile statement); how `bigbrotr sql` prints an error.

**Acceptance**
- [ ] `schema::reader_limits_never_break`, hostile and race: every mode is refused in the four forms while 4 `TempDb::new()` run; `getSetting` of each pin and of `max_memory_usage` keeps its value in every probe
- [ ] `schema::reader_limits_never_break`, restricted: N rows whole, N + 1 an error and no row, in one block and after it; `max_rows_to_read` and `max_execution_time = 1` over the limit fail with `TOO_MANY_ROWS` and `TIMEOUT_EXCEEDED`
- [ ] Mutants, run by hand on a ClickHouse of their own (never the shared engines), named in the PR: one pin left out turns the test red; the pins in `bb_reader` turn the race red
