Title: A problem says how long to wait and which narrower count would fit, in its body
Type: Feature
Labels: critical
Milestone: v0.4
Lane: core, serve, app
Depends on: #685, v04-core-problem-cut-not-kept

**Goal.** A script that gets a refusal from the CLI knows how long to wait, or what narrower read would pass, from the document alone.

**Context.** `docs/spec/api.md#errors` ("The wait is in the body", "The budget refusal says what would fit"; the rows `index-incomplete`, `query-too-broad`). Today the wait of `index-incomplete` is only in the `Retry-After` header, which the CLI does not have; the budget refusal names no window that fits; `index-incomplete` names one day while the code holds several (`crates/query/src/error.rs`, `days`).

**Design.** `ProblemDoc` gains `retry_after_s`; `index-incomplete` gains `insert_days` (a list of dates) and `progress` (0 to 100, the value of `status`). `query-too-broad` of a count gains `fits`: `{"since", "estimate": true}`, a later `since` with the same `until`, from one more estimate on a window cut in proportion to the budget; `null` when that window is still over it. A list is walked in slices and has no `fits`. The `fix` of `query-too-broad` names the export command of the same filter. The schema of `problem` and its golden documents change by additions. Ordinary cases: a rebuild of two insert days; a count that no window makes fit; a count with no `until`. Out of scope: the statuses and the `Retry-After` header over HTTP, `quota` (#v06-serve-problem-fields-cache).

**Acceptance**
- [ ] `problem::wait_is_in_the_body`: `event <id> --json` during a rebuild exits 1 with `index-incomplete`, `retry_after_s`, the `insert_days` that are rebuilt and `progress`
- [ ] `problem::fits_passes` (real engines): for `query --count` over the budget by time, the same count with `--since` = `fits.since` exits 0; for a count that no window makes fit, `fits` is `null`
- [ ] `problem::fields_of_each_type`: the golden problem of each type validates against the `problem` schema with the fields of its type only
