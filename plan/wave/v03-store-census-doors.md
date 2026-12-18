Title: The store gives the census its lock, its last round number and the rows of census status, so no census code needs an engine client
Labels: critical
Milestone: v0.3
Lane: store
Depends on: #557, #561, #562

**Goal.** `Store` has the three doors that the census role waits for, so `crates/census` builds on `store` alone (`docs/spec/code.md#dependency-rules`, rule 7).

**Context.** #563 stopped on a `Spec conflict:` (PR #1717, its table names the SQL): rule 7 holds, and `Store` has `collect_lock` only (`crates/store/src/pg/mod.rs`). The lock: `pg_try_advisory_lock(0x626263656e737573)` on a kept session (`docs/spec/data.md#postgresql`). A round is counted from 1 and never reset (`docs/spec/census.md#check-result`); its `checks` and `relay_state_log` rows are stored before its `rounds` row (`docs/spec/census.md#storage`). Fields: `docs/spec/census.md#reading`. Precedent: `store::Coordination`.

**Design.** Module `crates/store/src/census.rs`:
- `Store::census_lock() -> Result<CensusLock, Error>`: the try-lock on a new connection that the lock keeps and never opens again; `Error::CensusLocked` (exit 1; its `store_problem` arm by `docs/spec/code.md#compile-rule`) when another session of this database holds the key. `CensusLock::lost()` settles when that session ends: the census exits 1, so it never runs on a lost lock.
- `Store::last_round() -> Result<u32, Error>`: the highest round of `rounds`, of the census rows of `checks` (`method` below 128, `at` from the `started` of the newest `rounds` row on) and of `relay_state_log`; 0 with none.
- `Store::census_status()`: in one REPEATABLE READ READ ONLY transaction the relays by state and health, the candidates by status and the lock holder's `backend_start` (`None` when hidden); from ClickHouse the newest `rounds` row, the `unknown` rounds, the `checks` rows and the newest census `open` or `read`.

Its PR names the doors in the `store` row of `docs/spec/code.md#workspace` (`Spec change:`). Out of scope: the census side (#563); the doors of later census issues.

**Acceptance**
- [ ] `census_doors::one_lock`: two calls at once on one database give one `Ok` and one `CensusLocked`; the key held shared here is `CensusLocked`; the key held in another database of the server is not
- [ ] `census_doors::lost_on_end`: `pg_terminate_backend` of the lock's pid (from `pg_locks`) settles `lost()`; after the drop a new `census_lock` succeeds
- [ ] `census_doors::last_round_never_reused`: 0 on empty tables; `rounds` up to 12, census `checks` of round 13 and a `relay_state_log` row of round 14 give 14, each table's `max` as the test reads it; a collect row changes nothing
- [ ] `census_doors::status_equals_sql`: as the ClickHouse user `census`, on a seeded registry (every state and health, candidates `waiting` and `expired`) and stored rounds, each count equals the test's own SQL; the holder's start equals `pg_stat_activity` of the lock's pid; no lock, no holder
