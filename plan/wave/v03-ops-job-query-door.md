Title: Store::job_query opens the bulk door to the jobs crate: a caller's statement with a query id of the door
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store-ops

**Goal.** `crates/jobs` has one path to ClickHouse from the start of v0.4: `Store::job_query(sql, kind)`, the bulk door with its query ids, so the runner of #1987 can be built at once and every job statement is found by the cancel of a `migrate`.

**Context.** The review of PR #2102 at d853b607, must-fix 1: #1987 can start before the door exists, and `Store::clickhouse` is `pub(crate)` (`crates/store/src/lib.rs`), so no public function of `crates/store` runs a caller's statement. The door: `store::ops::bulk::Ids::tag` (`crates/store/src/ops/bulk.rs`, `pub(crate)`), ids `bulk:<database>:<kind>.<16 hex digits>`; a kind holds no `:`, so `bulk::cancel` finds only the ids of its database (`docs/spec/deploy.md#upgrade`, step 2). The rule: `docs/spec/flow.md#jobs-limits` ("The door is the one path from `crates/jobs` to ClickHouse") and `docs/spec/code.md#dependency-rules`, rule 7. #v03-schema-jobs-workload adds the profile `bb_jobs` inside this function; #1987 builds the runner on it; #v04-data-jobs-in-workload checks the statements of the runner.

**Design.** `impl Store` in `ops/bulk.rs`: `pub fn job_query(&self, sql: &str, kind: &str) -> Result<clickhouse::query::Query, Error>`: the statement of `sql` on the store's ClickHouse client, with a new id of `kind` from `Ids::tag`. `kind` is one or more of `[a-z0-9_.-]`: any other kind is refused before a statement exists, with an error that names it. `Ids` and `Store::clickhouse` stay inside the crate. Hostile, race and restricted cases: a kind with `:` (refused: its ids would not be found by the cancel); an empty kind (refused); two statements of one kind at once (two ids, as `tag` gives today). Out of scope: the workload and the memory limit (#v03-schema-jobs-workload), the runner (#1987).

**Acceptance**
- [ ] `bulk::job_query_from_outside`: a test of `crates/store/tests/` (outside the crate) sends an `INSERT … SELECT` through `Store::job_query`; its `system.query_log` row has an id `bulk:<its database>:<kind>.` and the rows written equal the test's own count
- [ ] `bulk::job_query_select`: a `SELECT` through it returns the rows that the test's own read of the same table gives
- [ ] `bulk::job_query_kind_refused`: the kinds `a:b`, `""` and `a b` are refused with an error that names the kind, and no `system.query_log` row has such an id
