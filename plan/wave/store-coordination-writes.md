Title: Store and Coordination open their PostgreSQL connection again after it ends, and Coordination writes the relay status rows of collect
Type: Task
Labels: critical, correctness
Milestone: v0.2
Lane: store

**Goal.** collect writes a host pause and its 10 s status tick through `store::Coordination`, and no read or write of `Store` or `Coordination` fails for good after a restart of PostgreSQL.

**Context.** Spec conflict line 2 of PR #1536 (#1388, `flow::host_pause_shared` and the 10 s tick) and the finding of #1388 on #611: `relay_status::pause_host` and `upsert_changed` need the client that `Store::postgres` keeps `pub(crate)`. The finding on #611 of 2026-12-15: nothing opens the connection of `Store` again, so `governor::run` on a `Store` writes no row after a restart and `go_ahead` pauses bulk work for ever; PR #1536 opens a new `Store` for it, and #1438 reads on a `Store` every 30 s. Spec: `docs/spec/collect.md#backoff` (rule 1), `docs/spec/flow.md#status`, `DECISIONS.md` "The status rows". Code: `crates/store/src/lib.rs` (`Store`, `postgres_client`), `crates/store/src/coordination.rs`, `crates/store/src/pg/rows/relay_status.rs` (the row functions, unchanged).

**Design.** `Store` and `Coordination` keep their libpq configuration and the client behind a lock; a call whose client is closed (`Client::is_closed`, or the error of a closed connection) opens a new one once and runs again. Only these shared connections do it: they hold no session state. A `Connection` of `collect_lock()` and a job lock are never opened again by this rule, because their end is the end of the lock. New: `Coordination::pause_host(relay, at, until, wait_s)` writes the pause into every row of the host of `relay`; `Coordination::upsert_relay_status(at, &[Tick])`. Out of scope: the calls from collect (#collect-flow-leftovers).

**Acceptance**
- [ ] `pg::reopens_after_terminate` (fault injection): `pg_terminate_backend` of the backend of a `Store` and of a `Coordination`; the next call of each public read and write of both succeeds; `governor::run` on one `Store` writes its row again at the first tick after PostgreSQL takes connections, by SQL on `governor`
- [ ] `coordination::pause_host_writes_every_row`: a host with 3 relays, 2 with a row and 1 without: a pause of one relay writes `refused_until` and `refused_wait` into all 3 by SQL, and a later `upsert_relay_status` of the same relays leaves both columns as they were
- [ ] Race: 100 rounds, each a pause write and a tick upsert of the same host at once on two `Coordination`s: every round ends with the pause in every row and the tick columns of the tick
- [ ] Restricted: the backend of a `collect_lock()` connection ends: no call opens it again, and `collect_locked()` of another session reads false; with PostgreSQL stopped each call returns its error within the connect timeout and never hangs
