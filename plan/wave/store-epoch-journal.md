Title: The writer keeps the sightings of an epoch's bodies in an epoch_journal row until the epoch is acknowledged, and Writer::complete_journal writes them after a crash
Type: Task
Labels: critical, correctness
Milestone: v0.2
Lane: store-schema, store

**Goal.** A crash of collect between the `events` and `sightings` steps of an epoch loses no sighting of its bodies: they wait in one PostgreSQL row until the epoch is acknowledged, and one store function writes them after the crash.

**Context.** #1405, PR #1446, PR #1454. The `DECISIONS.md` row "The epoch journal". Spec: docs/spec/flow.md#epoch (steps 1 and 5), docs/spec/data.md#postgresql (`epoch_journal`), docs/spec/data.md#writer-stopped, docs/spec/collect.md#start-stop-crash (step 3.0). Code: `crates/store/src/writer.rs`, `crates/store/src/pg/mod.rs` (`commit_epoch`), `crates/store/src/dedupe/fallback.rs`.

**Design.** A migration `migrations/postgres/0003_epoch_journal.sql` with the DDL of data.md, its row functions in `crates/store/src/pg/rows/`. `commit_steps` writes the journal row in parallel with `copy_relays`, only for an epoch with a body row that has a sighting, as an upsert on `epoch`; `commit_epoch` deletes it in the epoch transaction. Every chain insert carries the query id `chain:<database>:<table>`. `Writer::open` numbers the next epoch above every `batch` and `epoch_journal` row. `Writer::complete_journal()` first sends `SELECT 1` with each chain id and `replace_running_query = 1`, then, per row: the fallback key read, the missing relay copies, the sightings of the stored bodies with the journal's `ins`, `relay`, `method` and `first_seen`, the delete of the row; it returns per epoch the sightings written and the bodies not found. Cases: a crash before `events`; an `events` step cut between two month inserts; an insert still running on the server; provenance `off`. Out of scope: the call at the start (#collect-start-completes-journal), `doctor` (#doctor-epoch-cut).

**Acceptance**
- [ ] `chain::journal_row_until_acknowledged`: with the writer held after its `events` step, `epoch_journal` holds one row with one entry per sighting of the epoch's bodies; after the transaction none; an epoch with no body row, or with provenance `off`, writes none (by SQL).
- [ ] `chain::complete_journal_writes_stored_bodies_only`: a journal row with half of its bodies in `events`: the sightings of that half are written with the journaled values, none for the rest, the row is gone; a second run writes the same keys (by SQL on `sightings FINAL`).
- [ ] `chain::earlier_insert_cancelled_at_start`: the client of a large `events` INSERT with the chain id is dropped while the server still runs it; `complete_journal` returns after that insert ended: the `events` count is the same 10 s later, and every stored body of the row has its sighting.
- [ ] `chain::epoch_number_above_journal`: a journal row of epoch n with no `batch` row n: the next writer numbers its first epoch above n.
- [ ] `migrate` creates `epoch_journal` with the columns of docs/spec/data.md#postgresql (`crates/store/tests/schema/rows.rs`).
