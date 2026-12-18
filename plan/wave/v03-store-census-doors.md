Title: The store gives the census its lock, its last round number and the rows of census status, so no census code needs an engine client
Labels: critical
Milestone: v0.3
Lane: store, app
Depends on: #557, #561, #562

**Goal.** `Store` has the doors the census role waits for, so `crates/census` builds on `store` alone (`docs/spec/code.md#dependency-rules`, rule 7).

**Context.** PR #1717 (#563) names the SQL; `Store` has only `collect_lock`. The lock: `pg_try_advisory_lock(0x626263656e737573)` on a kept session (`docs/spec/data.md#postgresql`). A round is counted from 1 and never reset (`docs/spec/census.md#check-result`); its `checks` and `relay_state_log` rows come before its `rounds` row (`crates/store/src/writer/census.rs`). Fields: `docs/spec/census.md#reading`.

**Design.** Module `crates/store/src/census.rs`:
- `Store::census_lock() -> Result<CensusLock, Error>`: the try-lock on a kept connection, never opened again; `Error::CensusLocked` (exit 1; lane app: its `store_problem` arm, problem `census-locked`, title "another census holds this database", 503, fix `docker compose ps census`) when another session of this database holds the key. `CensusLock::lost()` settles when that session ends (the census exits 1).
- `Store::last_round() -> Result<u32, Error>`: the highest round of `rounds`, of the census rows of `checks` (`method` below 128, `at` from the `started` of the newest `rounds` row on, else all), of the PostgreSQL `relay_state_log` (written in the transaction of the change, before any ClickHouse row of its round) and of its ClickHouse copy (for a PostgreSQL that `reconcile` rebuilt); 0 with none.
- `Store::census_status()`: in one REPEATABLE READ READ ONLY transaction the relays by state and health, the candidates by status and the lock holder's `backend_start` (`None` when hidden); from ClickHouse the newest `rounds` row, the `unknown` rounds, the `checks` rows and the newest census `open` or `read` from `relay_latest`.

Out of scope: the census side (#563), other census doors.

**Acceptance**
- [ ] `census_doors::one_lock`: two calls at once on one database: one `Ok`, one `CensusLocked`; the key held shared here is `CensusLocked`; the key held in another database of the server is not
- [ ] `census_doors::lost_on_end`: `pg_terminate_backend` of the lock's pid (from `pg_locks`) settles `lost()`; once the key has left `pg_locks` (a hang guard only), a new `census_lock` succeeds
- [ ] `census_doors::last_round_never_reused`: 0 on empty tables; census `checks` of round 1 and no `rounds` row give 1; `rounds` up to 12, census `checks` of round 13 and a PostgreSQL `relay_state_log` row of round 14 with no copy give 14, each table's `max` as the test reads it; a collect row changes nothing
- [ ] `census_doors::status_equals_sql`: as the ClickHouse user `census`, on a seeded registry (every state and health, candidates `waiting` and `expired`) and stored rounds, each count equals the test's own SQL; the holder's start equals `pg_stat_activity` of the lock's pid; no lock, no holder
