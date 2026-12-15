Title: Store queues a sync job, gives the oldest to one taker, ends it, and gives the job of a dead taker to the next one
Type: Task
Labels: critical
Milestone: v0.2
Lane: store, store-schema

**Goal.** Through `Store`, `relay sync` queues a `job` row `sync:<relay id>` with its window, collect takes the oldest waiting `sync:` row as `running` and ends it `done` or `failed`, and a `running` row of a dead taker is taken again.

**Context.** #1378 and the job box of #1379. `docs/spec/collect.md#nip77`: without `--dry-run`, `relay sync` queues one `job` row (`name` `sync:<relay id>`, `args` the window, state `queued`), prints its id and exits 0; collect takes the row in its own schedule; while no collect runs, the row stays `queued`. `docs/spec/data.md#postgresql`, "Job lock": a running job holds `pg_try_advisory_lock(hashtext(name))` on a session it keeps open; a `running` row whose lock nobody holds belongs to a dead process, and the next runner takes it over. The table: `migrations/postgres/0001_record.sql`; no row function for it; `Store::postgres` is `pub(crate)`. Two lanes: row functions with no caller are dead code.

**Design.** `crates/store/src/pg/rows/job.rs`, as the other row files: typed rows, any `GenericClient`, times as arguments: `insert(name, args, at) -> id`, `take(prefix, at)`, `end(id, state, at)`. `take` runs on the connection that keeps the lock: the oldest row of the prefix, `queued` or `running`, under `FOR UPDATE SKIP LOCKED`, whose advisory key no backend holds by `pg_locks`, this connection included. Why: a session advisory lock is re-entrant, so `pg_try_advisory_lock` alone gives a taker its own running job again at its next 30 s read, or a second job of the same relay. It then takes the lock and sets `running` and `started`; `None` when no row waits. `end` sets the state and `ended` and frees the lock. `Store` doors: `queue_sync(relay, window)`, `take_sync()`, `end_sync(id, ok)`. Out of scope: the callers.

**Acceptance**
- [ ] `job::queue_take_end`: `queue_sync` then `take_sync` gives the row `running` with its window and `started`; `end_sync` sets `done` or `failed` and `ended`; oracle: the `job` row by SQL
- [ ] `job::one_taker`: 8 tasks, each on its own connection, take from 20 queued rows; each row is taken exactly once
- [ ] `job::dead_taker_taken_over`: fault injection: the backend of a taker is ended by `pg_terminate_backend` while its row is `running`; the next `take_sync` gets that row; a `running` row whose taker lives is never taken, by `take_sync` on another connection or on the taker's own
- [ ] `job::prefix_and_order`: a `discover:` row is never taken by `take_sync`; queued rows go oldest first; a second row of a relay whose job runs is not taken, also on the taker's connection
