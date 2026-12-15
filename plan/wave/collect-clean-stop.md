Title: The chain of collect sets a clean-stop mark after its last acknowledged epoch and the next writer clears it at its first take, so a live collect without its lock session never looks stopped
Type: Task
Labels: critical, correctness
Milestone: v0.3
Lane: store-schema, store
Depends on: #1511

**Goal.** `collect_stop.clean` is true only while no writer of collect can still write a row: the chain sets it when it ends normally, and the first take of the collect lock by each writer clears it before any request.

**Context.** Study #1500 and its `DECISIONS.md` row. Spec: docs/spec/statistics.md#clean-stop, docs/spec/data.md#postgresql (`collect_stop`, "Clean stop"), docs/spec/collect.md#start-stop-crash ("Clean stop"). Code: `take` in `crates/store/src/pg/mod.rs` (the token read of #1511), `chain::run` in `crates/store/src/chain.rs`.

**Design.** Migration (PostgreSQL): `collect_stop`, one row, as `collect_fence`. The first take of a `Connection` with the collect lock sets `clean = false` in a statement of its own after the token read, before the request that opened it; a later take writes nothing. `chain::run`, at its normal end (the input closed, no cold or held row left, the last epoch acknowledged), sets `clean = true` on the connection of the writer, within the 5 s of an epoch transaction. An error of that write is the error of `chain::run`: collect exits 1 and the mark stays false. `Store::collect_clean()` reads the mark. A census `Connection` writes no mark. Out of scope: the day closure (#day-closure-clean-stop); the prune (docs/spec/data.md#writer-stopped).

**Acceptance**
- [ ] `collect_lock::clean_mark_follows_the_writer`: a new writer: `clean` false before its first epoch; its input closes: `clean` true and every epoch in `batch`; the next `collect_lock()` returns with `clean` false. A `compile_fail` doc test: a `Writer` runs one chain, so a resume (a pause, a failed upgrade) needs a new `collect_lock()`.
- [ ] `collect_lock::lost_session_keeps_the_mark_false` (fault injection): the test ends the writer's backend (`pg_terminate_backend`) between two epochs, and again between its `sightings` and `sessions` steps: `clean` stays false through the gap and the take again; the input then closes: true.
- [ ] Race: 200 rounds, each a writer that ends cleanly and a new writer that commits one epoch with a sighting, beside a task that counts the new writer's rows in `sightings` and then reads `clean`: no round finds a row and then `clean` true.
- [ ] Hostile: a trigger of the test refuses `UPDATE` of `collect_stop` after the first take: `chain::run` returns the error at its end, and `clean` stays false.
- [ ] Restricted: a census writer whose backend ends never changes `clean`; with no `collect_stop` row `collect_lock()` returns an error and no session keeps the lock; `migrate` writes one row with false, a second run keeps it, and `V03_PG` of the settled-DDL test holds the table.
