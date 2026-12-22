Title: A problem says how long to wait and which narrower count would fit, in its body
Type: Feature
Labels: critical
Milestone: v0.4
Lane: core, serve, app
Depends on: #702, #692, #2396

**Goal.** A script that gets a refusal from the CLI knows how long to wait, or what narrower read would pass, from the document alone.

**Context.** `docs/spec/api.md#errors` ("The wait is in the body", "The budget refusal says what would fit"; the rows `index-incomplete`, `query-too-broad`, `rate-limited`, `token-scope`, `not-found`). Today the wait of `index-incomplete` is only in the `Retry-After` header that `crates/serve/src/http/problem.rs` writes, which the CLI does not have; the budget refusal names no window that fits; `index-incomplete` names one day while the code holds several (`crates/query/src/error.rs`, `days`).

**Design.** `ProblemDoc` gains `retry_after_s`, which `Problem` of `crates/serve` writes into its header from the one value; `index-incomplete` gains `insert_days` (a list of dates) and `progress` (0 to 100, the value of `status`). `query-too-broad` of a count gains `fits`: `{"since", "estimate": true}`, a later `since` with the same `until`. The window is cut by volume: one read of `bb.kind_day` for the kinds of the filter gives the newest days that hold the part of the events that the budget is of the estimate, then one more estimate checks it; `null` when that window is still over. With no `since` the window starts at the first day of `kind_day` from 2020 on. A list is walked in slices and has no `fits`. The type also gets the fields of the refusals over HTTP, for the issues that send them: `quota`, `needs`, and the value `route` of `what`, which the router gives for an unknown path. The schema of `problem` and its golden documents change by additions. Ordinary cases: a rebuild of two insert days; a count that no window makes fit; a count with no `until`. Out of scope: the quotas (#797) and the scopes (#791).

**Acceptance**
- [ ] `problem::wait_is_in_the_body`: `event <id> --json` during a rebuild exits 1 with `index-incomplete`, `retry_after_s`, the `insert_days` that are rebuilt and `progress`; over HTTP `retry_after_s` equals the `Retry-After` header
- [ ] `problem::fits_passes` (real engines): for a `query --count` over the budget with a `since`, and for one with no `since` on a record whose events are mostly of the last month, the same count with `--since` = `fits.since` exits 0; for a count that no window makes fit, `fits` is `null`
- [ ] `problem::fields_of_each_type`: the golden problem of each type validates against the `problem` schema with the fields of its type only; an unknown path of the router is `not-found` with `what` `route`
