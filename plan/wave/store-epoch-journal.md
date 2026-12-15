Title: The writer keeps the sightings of an epoch's bodies in an epoch_journal row until the epoch is acknowledged, and Writer::complete_journal writes them after a crash
Type: Task
Labels: critical, correctness
Milestone: v0.2
Lane: store-schema, store

**Goal.** A crash of collect between the `events` and `sightings` steps loses no sighting: one PostgreSQL row holds them until the acknowledgement, and one store function writes them after the crash.

**Context.** #1405, PR #1454. The `DECISIONS.md` row "The epoch journal". Spec: docs/spec/flow.md#epoch, docs/spec/data.md#postgresql, docs/spec/data.md#writer-stopped, docs/spec/collect.md#start-stop-crash (step 3.0). Code: `crates/store/src/writer.rs`, `crates/store/src/dedupe/fallback.rs`.

**Design.** A migration `migrations/postgres/0003_epoch_journal.sql` with the DDL of data.md. `commit_steps` writes the journal row in parallel with `copy_relays`, only for an epoch with a body row that has a sighting, as an upsert on `epoch`; `commit_epoch` deletes it in the epoch transaction. An insert with no deadline (`relays`, `events`, `sightings`, `sessions`) carries the query id `chain:<database>:<table>`; `Writer::locator` and the census epoch (`writer/census.rs`) send none. `Writer::open` numbers the next epoch above every `batch` and `epoch_journal` row. `Writer::complete_journal()` first sends `SELECT 1` with each chain id and `replace_running_query = 1` (60 s; code 216 is its error, before any read), then, per row: the fallback key read, the missing relay copies, the sightings of the stored bodies with the journaled values, the delete of the row; it returns per epoch the sightings written and the bodies not found. Out of scope: the start (#collect-start-completes-journal), `doctor` (#doctor-epoch-cut).

**Acceptance**
- [ ] `chain::journal_row_until_acknowledged`: with the writer held after its `events` step, `epoch_journal` holds one row with one entry per sighting of the epoch's bodies; after the transaction none; an epoch with no body row, or with provenance `off`, writes none.
- [ ] `chain::complete_journal_writes_stored_bodies_only`: a journal row with half of its bodies in `events`: only that half gets its sightings, with the journaled values; the row is gone; a second run writes the same keys (`sightings FINAL`).
- [ ] `chain::earlier_insert_cancelled_at_start`: a large `events` INSERT with the chain id, its client dropped while the server runs it: as `admin`, `system.processes` shows the id just before `complete_journal` and not when it returns; every body in `events` then has its sighting.
- [ ] `chain::skipped_locator_runs_beside_next_epoch`: the `id_index` insert of epoch n passes its deadline and still runs on the server (`system.processes`) when epoch n + 1 sends its own: the first `Writer::commit` of n + 1 returns `Ok`, and the day of n is in `marked_day`.
- [ ] `chain::epoch_number_above_journal`: a journal row of epoch n and no `batch` row n: the next writer starts above n.
- [ ] `migrate` creates `epoch_journal` with the columns of docs/spec/data.md#postgresql (`crates/store/tests/schema/rows.rs`).
