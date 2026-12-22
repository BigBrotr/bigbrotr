Title: A problem type has one status: cut-not-kept for an as_of that is not kept, and not-found says what was not found
Type: Feature
Labels: critical
Milestone: v0.4
Lane: core, serve, app
Depends on: #2263, #2167

**Goal.** A program tells a malformed request from a question that this installation cannot answer at a cut by the type of the problem, never by its status.

**Context.** `docs/spec/api.md#errors` (the rows `invalid-filter`, `cut-not-kept`, `not-found`; "One status per type"), `#cut` ("Where it is not"). Today `invalid-filter` is `400` for a malformed request and `422` for an `as_of` outside the days that can be asked or on a question that keeps only its last state; `stats --as-of` on such a question exits 2 with `invalid-filter`. The fields of a type are in `crates/core/src/doc/problem.rs`; the query errors in `crates/query/src/error.rs`.

**Design.** `ReadError::CutNotKept { as_of, available, recipe, methods }` maps to the type `cut-not-kept`, status 422, exit 2. `available` holds `from`, `to` and `month_ends` (the days that can be asked for the tables of the question), or `null` for a question that keeps only its last state; `recipe` is the number of the SQL recipe for `authors` and `overlap`, else `methods` is the section of the table in `docs/spec/statistics.md`. `invalid-filter` is `400` only. `not-found` gains `what`: `event`, `coordinate`, `author`, `relay`, `question` or `backup` (the backup that `restore` and `backup verify` do not find: #2167). The fix of a `cut-not-kept` names the newest day that can be asked. The same pull request changes each text of `docs/spec/` that still says `422 invalid-filter` for a cut and takes the row out of `api.md#names`. Ordinary cases: an `as_of` before the first insert day; an `as_of` before a `keep` boundary; a question of a later stage (`not-found` with `what` `question`). Out of scope: the HTTP statuses and `retry_after_s`.

**Acceptance**
- [ ] `problem::one_status_per_type`: every type of `api.md#errors` that the CLI prints has one status in the code, and the golden problem of each validates against the `problem` schema with the fields of its type only
- [ ] `stats::as_of_not_kept` (real engines): `stats authors --as-of <day>` and `stats overlap --as-of <day>` exit 2 with `cut-not-kept`, `available` `null` and their recipe; `stats events --as-of` with a day before the first insert day gives `available` with the first day
- [ ] `read::not_found_says_what`: an unknown event id, an unknown relay URL and `stats nosuch` each exit 4 with `what` `event`, `relay` and `question`, and the problem of a backup id that the target does not hold has `what` `backup`
