Title: A writer of collect that takes its lock again and finds another fence token exits, so a writer that lost its lock session never goes on after a prune
Type: Task
Labels: critical, correctness
Milestone: v0.3
Lane: store-schema, store, app

**Goal.** A writer of collect whose lock session ended gets `CollectFenced` at its next request when the fence token changed in between, and goes on as today when it did not.

**Context.** The plan review of PR #1503 (head 0daf1bb), must-fix 1; the `DECISIONS.md` row "The collect fence". Spec: docs/spec/collect.md#collect-fence, docs/spec/collect.md#role, docs/spec/data.md#postgresql (`collect_fence`, "Collect fence"). Code: `take` and `Connection::open` in `crates/store/src/pg/mod.rs`; the gap opens at `connection.reset()` in `writer.rs` and in `SessionIds::next`; the error table of `crates/bigbrotr/src/main.rs`.

**Design.** Migration (PostgreSQL): `collect_fence`, one row, as `chain_token`. `take` reads the token in a statement of its own after the lock is held, on each of its paths. `Connection` keeps the token of its first take; a later take that finds another token returns `Error::CollectFenced` and drops the new session, so the lock is free again. `chain::run` ends on it as on `CollectLocked`; `main.rs`: exit 1, problem `collect-fenced`. `Store::fence_collect()` replaces the token (`gen_random_uuid()`); the prune calls it (#prune-pauses-collect) before it reads the lock, so `take` reads no `prune_pause`. A `Connection` without the collect lock (census, `Connection::new(.., false)`) reads no token. Out of scope: the pause (#prune-pauses-collect, #collect-pauses-for-prune); study #1500.

**Acceptance**
- [ ] `collect_lock::new_fence_stops_the_writer`: a writer holds the lock; the test ends its backend (`pg_terminate_backend`) and calls `fence_collect()`: the next commit of an epoch with a body and the next block of session ids return `CollectFenced` (exit 1); `batch`, `session_id` and `events` are as before; `pg_locks` shows the lock free; a new `collect_lock()` then succeeds.
- [ ] `collect_lock::fence_or_lock_is_seen` (race): 200 rounds, each with a new writer whose backend is ended: its next commit runs beside a task that calls `fence_collect()` and then reads `collect_locked`. No round has both a free lock read and an acknowledged commit.
- [ ] Fault injection: the token replaced while the session lives: the next 3 epochs are acknowledged; a backend ended with no new token: `lock_taken_again_after_every_backend_ends` passes unchanged; `chain::run` returns `CollectFenced` at once, with no retry.
- [ ] Hostile: `collect_fence` with no row: `collect_lock()` returns an error and no session keeps the lock.
- [ ] Restricted: a writer without the collect lock (as census opens it) whose backend ends after `fence_collect()`: its next commit is acknowledged on a new session, and `pg_locks` shows no collect lock.
- [ ] `migrate`: `collect_fence` has one row, and a second run keeps its token; the settled-DDL test of the PostgreSQL schema holds the table.
