Title: The jobs crate runs one SQL file over insert days, one block at a time, each after the governor's go-ahead
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data, data-io
Locks: deps
Depends on: #499, #560, #557

Replaces: #687

**Goal.** The crate `jobs` exists with `JobsCmd`, a loader of the SQL files in `crates/jobs/sql/`, and a runner that runs one file over a range of insert days and asks `store::governor::go_ahead` before each block, so that every statistics issue adds SQL and tests, not machinery.

**Context.** `docs/spec/code.md#workspace` (`jobs`: `JobsCmd`, `stats`, `io::{IoCmd, …}`), `#dependency-rules` rule 7 ("analytics SQL lives in `crates/jobs/sql/`, never inline"), `#migrations`. The insert rules: `docs/spec/statistics.md#rules` (tokens `'<table>:<epoch>:<d>'`; `max_insert_block_size = 1048449`, `min_insert_block_size_rows = 1048449`, `min_insert_block_size_bytes = 268402944`). The go-ahead is the store's: `store::governor::go_ahead` (`crates/store/src/governor.rs`, #623) reads the `governor` row and gives `pause` for a row older than 30 s; the case with no collect is #v04-store-go-ahead-alone, inside that function. This is the contract issue of the data and data-io sub-lanes (`docs/spec/code.md#lanes`); it adds the crate to the workspace, hence the `deps` lock.

**Design.** `crates/jobs/src/lib.rs`: `JobsCmd`, public, which the binary joins (#v04-app-cli-tree); `stats::sql::load(name)` reads a file with named parameters; `stats::run::days(range, file)` calls `go_ahead` before each block and waits while it is not `may_start`, with no check of its own. It creates `crates/jobs/src/io/mod.rs` with an empty `IoCmd` flattened into `JobsCmd`, so the data-io issues never edit `lib.rs`. Two text checks in the layer tests. Out of scope: the checkpoint (#v04-data-day-steps), the replay rules (#707), rebuilds (#v04-data-rebuild-run), every table's SQL, the binary's `--help`.

**Acceptance**
- [ ] `layers::no_inline_group_by_in_jobs`: fails on a planted `"SELECT kind, count() FROM t GROUP BY kind"` string literal in a `.rs` file of `crates/jobs/`, passes without it
- [ ] `layers::job_inserts_pin_block_size`: fails on a planted `INSERT` in `crates/jobs/sql/` without the three block size settings, passes without it; it runs in `tools/gate full`
- [ ] `run::asks_go_ahead_before_each_block`: on real engines, with the `governor` row written by the test, `bulk = pause` starts no block; `may_start` starts the first block; a `pause` row written between two blocks holds the second, as `system.query_log` shows
- [ ] `crates/jobs/src/io/mod.rs` exists with `IoCmd` flattened into the public `JobsCmd`
