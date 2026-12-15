Title: The writer keeps the sightings of an epoch's bodies in an epoch_journal row until the epoch is acknowledged, and Writer::complete_journal writes them after a crash
Type: Task
Labels: critical, correctness
Milestone: v0.2
Lane: store-schema, store

**Goal.** A crash of collect between the `events` and `sightings` steps of an epoch loses no sighting of its bodies: they wait in one PostgreSQL row until the epoch is acknowledged, and one store function writes them after the crash.

**Context.** #1405 and PR #1446: one kill of collect left 2,304 bodies with no sighting that the range again never sighted, and `collect` may not delete (code 497). The answer: the `DECISIONS.md` row "The epoch journal". Spec: docs/spec/flow.md#epoch (steps 1 and 5), docs/spec/data.md#postgresql (`epoch_journal`), docs/spec/collect.md#start-stop-crash (step 3.0). Code: `crates/store/src/writer.rs` (`commit_steps`, `copy_relays`, `Writer::open`), `crates/store/src/pg/mod.rs` (`commit_epoch`), `crates/store/src/dedupe/fallback.rs` (the key read).

**Design.** A migration `migrations/postgres/0003_epoch_journal.sql` with the DDL of data.md, and its row functions in `crates/store/src/pg/rows/`. `commit_steps` writes the journal row in parallel with `copy_relays`, only for an epoch with a body row that has a sighting, as an upsert on `epoch` (a retry of the epoch writes it again). `commit_epoch` deletes it in the epoch transaction. `Writer::open` numbers the next epoch above every `batch` and every `epoch_journal` row, so a new epoch never takes the number of a cut one. `Writer::complete_journal()` reads each row, finds its stored bodies with the fallback key read, copies the missing relays, inserts their sightings with the journal's `ins`, `relay`, `method` and `first_seen`, deletes the row, and returns per epoch the sightings written and the bodies not found. Cases: a crash after the journal row and before `events` (no body, no sighting); an `events` step cut between two month inserts; provenance `off` (no row). Out of scope: the call at the start of collect (#collect-start-completes-journal) and `doctor` (#doctor-epoch-cut).

**Acceptance**
- [ ] `chain::journal_row_until_acknowledged`: with the writer held after its `events` step, `epoch_journal` holds one row with one entry per sighting of the epoch's bodies; after the transaction it holds none; an epoch with no body row and an epoch with provenance `off` write none (by SQL).
- [ ] `chain::complete_journal_writes_stored_bodies_only`: a journal row with half of its bodies in `events`: the sightings of that half are written with the journaled values, none for the other half, and the row is gone; a second run on the same row writes the same keys (by SQL on `sightings FINAL`).
- [ ] `chain::epoch_number_above_journal`: a journal row of epoch n with no `batch` row n: the next writer numbers its first epoch above n.
- [ ] `migrate` creates `epoch_journal` with the columns of docs/spec/data.md#postgresql (`crates/store/tests/schema/rows.rs`).
