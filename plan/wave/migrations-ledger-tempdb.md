Title: A ledger of migrations builds the v0.1 schema of both engines, and TempDb gives each test its own migrated pair
Type: Task
Labels: critical
Milestone: v0.1
Lane: store, store-ops, store-schema
Depends on: members-name-their-crates, dev-storage-policies

Replaces: #505

**Goal.** `store::migrations` applies the numbered SQL files of both engines once each, in order, records them in a ledger, refuses a changed file or a newer schema, and the `testkit` feature gives every test a fresh, migrated database pair with the real users.

**Context.** The PR says `Closes` for this issue and for #505, whose work it does. v0.1 tables (`docs/spec/code.md#migrations`): ClickHouse `events`, `sightings`, `sessions`, `relays`, `config_log`, `id_index`, `tags`; PostgreSQL `host` (columns `id`, `name`, `network` only), `relay`, `cursor`, `batch`, `job` and the sequence `session_id` (`docs/spec/data.md#postgresql`). DDL: `docs/spec/data.md#events`, `#sightings`, `#sessions`, `#relays`, `#small-record`, `#partitions`, `#codecs`, `#projection`, `#sizes`, `#engines`. The policies `record` and `derived`: #dev-storage-policies; `clap`, `sha2`, `hex`, `serde`: #members-name-their-crates. Ledger `schema_migrations`: `docs/spec/data.md#migrations`; `migrate`: `docs/spec/cli.md#migrate`. Users and the test kit: `docs/spec/code.md#isolation`, `#integration` (ClickHouse `collect`, the admin user of the URL, the one PostgreSQL role `bigbrotr`).

**Design.** `migrations/clickhouse/NNNN_record.sql` and `migrations/postgres/NNNN_record.sql` (the first free number) copy the v0.1 DDL, each declared `online`. The ClickHouse file creates `collect` only when missing and grants it SELECT and INSERT on the migrated database, no DROP; the PostgreSQL file creates no role. `crates/store/src/migrations/` holds a static list through `include_str!`. `migrate(&Store, Mode::{Apply, Check})` takes `pg_advisory_lock`, applies the missing versions in order and writes each ledger row with the file's SHA-256; a changed hash or a version newer than the binary is an error naming it, exit 2. It also creates `crates/store/src/ops/mod.rs` with an empty `OpsCmd` flattened into `StoreCmd`, and `crates/store/src/pg/rows/`: the sub-lanes never edit `lib.rs`. `TempDb::new()` makes the pair `t_<unix>_<random>` (standard library only), migrates, and holds at most 2 connections per engine; `Drop` removes only that pair, never a user. Out of scope: `doctor` (#509), the writer (#506), v0.2 tables, the settled-DDL and heavy declaration tests, the schema lock (v0.3).

**Acceptance**
- [ ] `list_equals_directory` and `every_column_names_a_codec` pass, and each fails on a planted fault
- [ ] `migrate::twice_is_noop` and `migrate::changed_file_refused` (a test edits the ledger hash; the error names the file)
- [ ] `migrate::newer_schema_refused`: a ledger version above the last known one gives exit 2, names both versions, and changes nothing
- [ ] `testkit::collect_user_cannot_drop`: as `collect`, `DROP TABLE events` fails with an access error and `INSERT INTO events` works
- [ ] `cargo test -p bigbrotr-store` builds `OpsCmd` empty and flattened: `StoreCmd` lists `migrate`, and `crates/store/src/ops/mod.rs` exists
- [ ] `testkit::parallel_databases`: 16 `TempDb::new()` at once pass; afterwards the ClickHouse user `collect` and the PostgreSQL role `bigbrotr` exist, and no test database is left
