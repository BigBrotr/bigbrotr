Title: The writer keeps the sightings of an epoch's bodies in an epoch_journal row until the epoch is acknowledged, and Writer::complete_journal writes them after a crash
Type: Task
Labels: critical, correctness
Milestone: v0.2
Lane: store-schema, store
Depends on: store-chain-ids

**Goal.** A crash of collect between the `events` and `sightings` steps loses no sighting: one PostgreSQL row holds them until the acknowledgement, and one store function writes them after the crash.

**Context.** #1405, PR #1454. The `DECISIONS.md` row "The epoch journal". Spec: docs/spec/flow.md#epoch, docs/spec/data.md#postgresql, docs/spec/data.md#writer-stopped, docs/spec/collect.md#start-stop-crash (step 3.0). Code: `crates/store/src/writer.rs`, `crates/store/src/dedupe/fallback.rs`.

**Design.** A PostgreSQL migration with the `epoch_journal` DDL of data.md. `commit_steps` writes the journal row on the lock session of the writer, in parallel with `copy_relays` and before the `events` step, only for an epoch with a body row that has a sighting, as an upsert on `epoch`; `commit_epoch` deletes it in the epoch transaction. `Writer::open` numbers the next epoch above every `batch` and `epoch_journal` row. `Writer::complete_journal()` first calls `stop_earlier_inserts` (#store-chain-ids): its error is the error of the call, before any read. Then, per row: the fallback key read, the missing relay copies, the sightings of the stored bodies with the journaled values, the delete of the row; it returns per epoch the sightings written and the bodies not found. Cases: a journal write that finds the lock taken (no body of the epoch is sent); a crash inside the completion; an epoch sent again. Out of scope: the start (#collect-start-completes-journal), `doctor` (#doctor-epoch-cut).

**Acceptance**
- [ ] `chain::journal_row_until_acknowledged`: with the writer held after its `events` step, `epoch_journal` holds one row with one entry per sighting of the epoch's bodies; after the transaction none; an epoch with no body row, or with provenance `off`, writes none.
- [ ] `chain::complete_journal_writes_stored_bodies_only`: a journal row with half of its bodies in `events`: only that half gets its sightings, with the journaled values; the row is gone; a second run writes the same keys (`sightings FINAL`).
- [ ] `chain::completion_waits_for_a_running_insert`: a journal row, and a large `events` INSERT of its bodies with the chain id, its client dropped while the server runs it: when `complete_journal` returns, `chain_inserts_running` is 0 and every body in `events` has its sighting.
- [ ] `chain::epoch_number_above_journal`: a journal row of epoch n and no `batch` row n: the next writer starts above n.
- [ ] `migrate` creates `epoch_journal` with the columns of docs/spec/data.md#postgresql (`crates/store/tests/schema/rows.rs`).
