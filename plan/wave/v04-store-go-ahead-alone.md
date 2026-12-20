Title: governor::go_ahead runs one governor tick itself when no session holds the collect lock
Type: Feature
Labels: critical
Milestone: v0.4
Lane: store

**Goal.** `store::governor::go_ahead` gives the go-ahead of bulk work also when collect is stopped: with no session on the collect lock it runs one governor tick on the engine and goes ahead by its result, so that an import, a rebuild and the day job run on an installation without collect, under the same disk guards and parts limit.

**Context.** `docs/spec/flow.md#governor`: "One exception: when no session holds the collect lock (`pg_locks`), no live collection is there to protect, so the job runs one governor tick itself before each block and goes ahead by its result". `docs/spec/flow.md#status`: such a tick writes the `governor` row with no `collect` key, and the upsert keeps the part of collect. `crates/store/src/governor.rs`: `go_ahead` reads the row and gives `pause` for an absent row or one older than 30 s; `Governor::new` with no feed; `Store::collect_locked()` (`crates/store/src/pg/mod.rs`). Without this, installation B of `docs/EXIT.md#v0.4` row 3 (no collect) waits for ever; the monitor-only install of v0.5 needs it too. Callers: `ops::rebuild`, `backup verify`, maintain, the jobs runner (#v04-data-jobs-runner), the import (#v04-io-import-run).

**Design.** In `go_ahead`: `collect_locked()` false gives one `Governor::tick` of a governor with no feed (live load 0), whose `bulk` is the answer and whose row is written; true keeps the read of the row. A lock taken between the read and the tick changes nothing: the next block reads the row of collect. Out of scope: the callers, the governor's rules.

**Acceptance**
- [ ] `governor::go_ahead_without_collect`: no session on the collect lock and no `governor` row: calm engines give `may_start` and a row with no `collect` key; free disk under the guard, or a partition over the parts limit, gives `pause`
- [ ] `governor::go_ahead_alone_equals_collect_tick` (differential): on the same engine state, the `bulk` of the tick without collect equals the `bulk` that collect's governor writes with live load 0
- [ ] `governor::go_ahead_with_collect_reads_the_row`: with a session on the collect lock, a row 31 s old gives `pause` and no tick runs (no row written)
- [ ] `governor::alone_tick_keeps_collect_part`: a tick without collect after a row of collect keeps the `collect` key of that row
