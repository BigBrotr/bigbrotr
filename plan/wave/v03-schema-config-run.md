Title: The PostgreSQL schema gets config_run, the configuration that each role started with, and its row functions
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store-schema, store

**Goal.** PostgreSQL keeps, per role, the hash and the normalized values of the configuration it started with, so `config check` and `status` compare the file on disk with what runs, also with ClickHouse stopped.

**Context.** `docs/spec/data.md#postgresql` (`config_run`: the DDL, the bullet), `docs/spec/config.md#config-check` (the first line; the hash), `docs/spec/config.md#reload`, `docs/spec/api.md#res-status` (`config_hash`, `config_applied`). The source is decided in this plan: `DECISIONS.md`, the row "The configuration that each role runs is a PostgreSQL row". `config_log` is in ClickHouse and keeps only `[collect]`. The later issue #1579 asked for this source. The pattern: `role_status` (#557, closed), its row file `crates/store/src/pg/rows/role_status.rs` and its door `Coordination::upsert_role_status`.

**Design.** The table goes into `migrations/postgres/0001_record.sql`, edited in place (`docs/spec/data.md#fold`; no second file, no `ALTER TABLE`), with the DDL of `docs/spec/data.md#postgresql`. `crates/store/src/pg/rows/config_run.rs`: `put(c, role, at, hash, config)` (one upsert that replaces every column) and `all(c)` (every row, in role order). Doors: `Store::put_config_run` for the roles and `Coordination::config_runs` for `config check` and `status`. Hostile, race and restricted cases: a `config` that is not a JSON object is refused by the table; two starts of one role at once leave one whole row; a read as the user of the CLI with no row gives an empty list. Out of scope: who writes and who reads (#v03-app-config-running).

**Acceptance**
- [ ] `config_run` is in the list `V03_PG` of `crates/store/tests/schema/settled.rs`: `schema::tables_match_data_md` then finds the table that `migrate` makes on an empty database and holds it to the DDL of `docs/spec/data.md#postgresql`
- [ ] `config_run::put_and_read` (real engines): two `put` of one role keep one row with the second values; `all` gives each role's row with its `config` equal to the JSON written (the test's own SQL)
- [ ] `config_run::refused_values`: a role outside the four and a `config` that is not an object are refused, and `put` returns the error
- [ ] `config_run::empty`: `Coordination::config_runs` on a database with no row gives an empty list, never an error

Harden-phase boxes: on #2114 (build first, 2026-12-21).
