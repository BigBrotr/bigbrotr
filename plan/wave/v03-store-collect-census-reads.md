Title: Store gives collect and the census the endpoint row of each relay, writes the census result of step 1, and gives collect its history sums per relay and month
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store

**Goal.** collect and the census read and write through `Store` every row that one walk per endpoint and the history progress of `status` need, so their issues stay in their own lanes.

**Context.** The review of PR #2102 at db31921e, must-fix 1: no function of `crates/store/src` reads the `endpoint` table (`crates/store/src/pg/rows/endpoint.rs` has only `upsert`), and `crates/store/src/coverage.rs` (`covered`, `recoveries`, `served`) gives no `found` or `pages`. The census reaches PostgreSQL only through `Store`. The same split as #1432 and #1482. Users of these reads: #v03-census-catch-all-step (the round and its result), #v03-collect-history-once-per-endpoint (which path walks), #v03-status-history-progress (the sums). The table: `docs/spec/data.md#postgresql`, `endpoint`; the key of a URL: the parent path of `docs/spec/census.md#alias-test` (`''` at the root, `/relay` for `/relay/x`). History sessions: the `HISTORY` filter of `coverage.rs`; columns `found`, `bytes`, `pages`: `docs/spec/data.md#sessions`.

**Design.** `Store` methods, SQL inline in `crates/store/src/pg/mod.rs` and `coverage.rs`, as #1432 (`pg/rows/` is lane `store-schema`, and this issue only calls `endpoint::upsert`). `relay_endpoints()`: for each relay of the registry, its endpoint key from its URL (the URL rules of `core`) and the row of that key, or none. `endpoint_result(e)`: writes one step 1 result through `endpoint::upsert`. `history_sums()`: per relay and `created_at` month of `t_from` (the partition of rule 2), the sums of `found`, `bytes` and `pages` and the count of its closed history sessions, as the user `collect` from `sessions FINAL`. Hostile, race and restricted cases: a stored URL that the URL rules refuse (that relay has no key, the others go on); an `open` row and its final row (`FINAL`: counted once); an import pseudo relay (no host: no key). Out of scope: the round and the reading of step 1 (census), the plan rule (collect), `status` (app).

**Acceptance**
- [ ] `endpoints::per_relay` (real engines): relays at the root, at `/a`, at `/relay/x` and `/relay/y` of one host and one on another port get the keys of the parent rule, and each gets the row that the test's own `SELECT` of `endpoint` gives for its key, none where no row exists
- [ ] `endpoints::write_result`: a catch-all result and a by-path result are read back by `relay_endpoints`; a second result for the same key replaces the first, with its `catch_all_at`
- [ ] `coverage::history_sums`: per relay and month, the sums and the count equal the test's own fold over the same rows, with an `open` row, a `live` session, a live recovery `req` row and a replaced row in the fixture
