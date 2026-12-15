Title: Store queues a sync job, gives the oldest to one taker, ends it, and gives the job of a dead taker to the next one
Type: Task
Labels: critical
Milestone: v0.2
Lane: store, store-schema

**Goal.** `relay sync` queues a `job` row `sync:<relay id>` with its window, collect takes the oldest waiting `sync:` row as `running` and ends it `done` or `failed`, and a `running` row of a dead taker is taken again.

**Context.** #1378 and the job box of #1379. `docs/spec/collect.md#nip77`: the `job` row (`name` `sync:<relay id>`, `args` the window, state `queued`). `docs/spec/data.md#postgresql`, "Job lock": a running job holds `pg_try_advisory_lock(hashtext(name))` on a session it keeps open; a `running` row whose lock nobody holds is of a dead process: the next runner takes it over. Two lanes: `job` has no row function, and one with no caller is dead code.

**Design.** `crates/store/src/pg/rows/job.rs`, as the other row files: `insert(name, args, at) -> id`, `take(prefix, at)`, `end(id, state, at)`. `take`, one transaction on the connection that keeps the lock: the oldest row of the prefix, `queued` or `running`, under `FOR UPDATE SKIP LOCKED`, whose advisory key no backend holds by `pg_locks`, this connection included: a session advisory lock is re-entrant, so `pg_try_advisory_lock` alone gives a taker its own running job again, or a second job of its relay. The match: `locktype = 'advisory'`, the current `database`, `objsubid = 1`, `classid` and `objid` the high and low 32 bits of the key (`hashtext('sync:1')` is negative: `classid` 4294967295). Then `pg_try_advisory_lock`: on false (another connection took the key) it rolls back and gives `None`; on true the row is `running` with `started`. `end` sets the state and `ended` and frees the lock. `Store` doors: `queue_sync(relay, window)`, `take_sync()`, `end_sync(id, ok)`. Callers: #app-relay-sync.

**Acceptance**
- [ ] `job::queue_take_end`: `queue_sync` then `take_sync` gives the row `running` with its window and `started`; `end_sync` sets `done` or `failed` and `ended`; by SQL
- [ ] `job::one_taker`: 8 tasks, one connection each, take and end 20 queued rows, 2 of one relay: each row is taken exactly once, and those 2 never run at once
- [ ] `job::dead_taker_taken_over`: fault injection: `pg_terminate_backend` ends the backend of a taker while its row is `running`: the next `take_sync` gets that row. A `running` row whose taker lives is never taken, from another connection or the taker's own, for `sync:1` (negative `hashtext`) and `sync:3` (positive); the same key held in a second test database holds no row
- [ ] `job::prefix_and_order`: `take_sync` never takes a `discover:` row; queued rows go oldest first; a second row of a relay whose job runs is not taken, also on the taker's connection
