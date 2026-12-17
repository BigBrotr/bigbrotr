Title: Store and Coordination open their PostgreSQL connection again after it ends, and Coordination writes the relay status rows of collect
Type: Task
Labels: critical, correctness
Milestone: v0.2
Lane: store

**Goal.** collect writes a host pause and its 10 s status tick through `store::Coordination`, and no read or write of `Store` or `Coordination` fails for good after a restart of PostgreSQL.

**Context.** Spec conflict line 2 of PR #1536 (#1388) and the findings of #1388 on #611: `relay_status::pause_host` and `upsert_changed` need the client that `Store::postgres` keeps `pub(crate)`; nothing opens the connection of `Store` again, so `governor::run` writes no row after a PostgreSQL restart and `go_ahead` pauses bulk work for ever (2026-12-15). Spec: `docs/spec/collect.md#backoff` (rule 1), `docs/spec/flow.md#status`. Code (`crates/store/src/`): `lib.rs`, `coordination.rs`, `pg/rows/relay_status.rs`.

**Design.** `Store` and `Coordination` keep their libpq configuration and the client behind a lock. A call whose client is closed (`Client::is_closed`, or a closed-connection error) opens a new one once, and runs again only when its statement did not go out or is idempotent (a read, `pause_host`, an upsert); else it returns its error: `count_connection` sent twice counts twice. A `Connection` of `collect_lock()` or a job lock is never opened again: its end is the end of the lock. New: `Coordination::pause_host(relay, at, until, wait_s)` writes the pause into every row of the host of `relay`, and `relay_status::pause_host` keeps the later end (`GREATEST(s.refused_until, EXCLUDED.refused_until)`, with the `refused_wait` of that end); `Coordination::upsert_relay_status(at, &[Tick])`. Out of scope: the calls from collect (#collect-flow-leftovers).

**Acceptance**
- [ ] `pg::reopens_after_terminate` (fault injection): `pg_terminate_backend` of the backends of a `Store` and a `Coordination`: the next call of each public read and write succeeds; `governor::run` on a `Store` writes its `governor` row (SQL) at the first tick after PostgreSQL takes connections
- [ ] `coordination::pause_host_writes_every_row`: a host with 3 relays, 2 with a row and 1 without: a pause of one relay writes `refused_until` and `refused_wait` into all 3 by SQL; a later `upsert_relay_status` leaves both as they were, and an older pause written after them leaves both too
- [ ] Race: 100 rounds of a pause and a tick upsert of one host at once on two `Coordination`s: each ends with the pause and the tick columns in every row
- [ ] `pg::no_second_count` (fault injection): a test TCP proxy drops the answer to `count_connection`: the call returns its error, `conns_hour` and `conns_day` (SQL) grew by 1, and the next call succeeds
- [ ] Restricted: a `collect_lock()` connection whose backend ends is never opened again, and `collect_locked()` elsewhere reads false; with PostgreSQL stopped each call returns its error within the connect timeout
