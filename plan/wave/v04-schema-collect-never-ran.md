Title: A database where collect never ran starts with the clean-stop mark set, so an installation without collect closes its insert days
Type: Feature
Labels: critical
Milestone: v0.4
Lane: store-schema

**Goal.** A PostgreSQL migration sets `collect_stop.clean = true` on a database where collect never ran, so that an installation without collect closes the insert days of its imports, and the first take of the collect lock clears the mark as after a clean stop.

**Context.** `docs/spec/statistics.md#clean-stop`, `docs/spec/data.md#postgresql` ("Clean stop"), the `DECISIONS.md` row "A database where collect never ran starts with the clean-stop mark set". Today `migrations/postgres/0007_collect_stop.sql` writes `clean` false, and `last_closed` (`crates/store/src/ops/doctor/day.rs`) keeps every day open for a collect that has not stopped and has no `batch` row. So installation B of `docs/EXIT.md#v0.4` row 3, which never starts collect, never closes the day of its import; so does the B of #v04-io-roundtrip-gate and the monitor-only install of v0.5. Collect writes the journal row of an epoch before its `events` step, so with no `batch` and no `epoch_journal` row it has left no row of the record. The first take of a writer replaces the fence token and clears the mark (`crates/store/src/pg/mod.rs`); a later take only reads the token and exits 1 when it changed.

**Design.** A new numbered `online` PostgreSQL migration, one transaction: `pg_try_advisory_xact_lock` on the collect key; when it gets it and there is no `batch` row with `writer = 'collect'` and no `epoch_journal` row, `UPDATE collect_stop SET clean = true` and a new `collect_fence` token. The file takes the next free number when its PR merges. Out of scope: the closure rule (#1577, #1580), imports.

**Acceptance**
- [ ] `migrate::collect_never_ran_sets_the_mark`: a new database after `migrate` has `clean = true`; databases at the v0.3 set with a `batch` row of collect, with an `epoch_journal` row, or with a session on the collect lock keep `false` and their token after the new migration
- [ ] `migrate::installation_without_collect_closes_days` (oracle): on a new database, a `batch` row of `import:1` of day *d* and its job row `done`: `closed_days` holds *d* on day *d* + 1, by the rule of `docs/spec/statistics.md#day-job`
- [ ] `migrate::writer_before_the_mark_is_fenced` (fault injection): a writer of collect takes its lock on the v0.3 set, its session ends before its first journal row, the migration runs: the writer's next take exits fenced and writes nothing; a new writer's first take clears the mark, and its epoch sealed on *d* keeps *d* open until its `batch` row
- [ ] `list_equals_directory` and `schema::tables_match_data_md` pass with the new file; the tests above are in `crates/store/tests/migrate.rs`
