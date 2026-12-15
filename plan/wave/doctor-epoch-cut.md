Title: doctor counts no body that a journal row of a stopped collect holds, and warns epoch-cut with the start of collect as the fix
Type: Task
Labels: critical, correctness
Milestone: v0.2
Lane: store-ops
Depends on: store-epoch-journal

**Goal.** Between a crash of collect inside an epoch and its next start, `doctor` reports the cut epoch as a state of collect with its fix, not as a broken record; a body with no sighting and no journal row still fails, and no query of another user holds it.

**Context.** #1405: `doctor` gave exit 3 for the bodies of a cut epoch. An `epoch_journal` row (#store-epoch-journal) holds them until the next start. Spec: docs/spec/data.md#writer-stopped, docs/spec/cli.md#doctor (`epoch-cut`), docs/spec/data.md#write-chain ("The epoch in flight"). Code: `crates/store/src/ops/doctor.rs`.

**Design.** The wait before the second read of `events_without_sighting` ends at a newer `batch` row, or when the writer has stopped: the collect lock is free and `store::chain_inserts_running` (#store-chain-ids) is 0. `doctor` calls it only while the lock is free, inside the 300 s bound; an insert still running at the bound is `epoch-in-flight`. Its error is the error of `doctor`, never "stopped" (code 497 is already `store-privilege`, exit 2). Then it reads the journal keys first and makes the second read without them: a start that completes a row between the two wrote its sightings before the delete. Per journal row, one finding with severity `warning`: key `invariants.events_without_sighting`, detail `collect stopped in epoch <n> after its bodies; its next start writes their <k> sightings`, fix `docker compose start collect`. Cases: two journal rows; `reader` holds the public start of a chain id (hostile); a start between the two reads (race); a user with no grant (restricted).

**Acceptance**
- [ ] `doctor::journaled_cut_epoch_is_no_fault`: as `collect`, the lock free, a journal row of k bodies with no sighting: `events_without_sighting` 0, one `warning` finding that names the epoch and k, exit 0.
- [ ] `doctor::waits_for_a_running_chain_insert`: the lock free and an `events` INSERT with the chain id still running: `doctor` counts after it ended, with the count of the ended insert.
- [ ] `doctor::foreign_query_is_no_chain_insert`: the lock free, a body with no sighting, a query of `reader` with the id `chain:<database>:events`: `doctor` returns its document, with that body counted, while that query still runs.
- [ ] `doctor::no_processes_read_is_an_error`: the lock free, a body with no sighting, as `census`: no report, the engine's `ACCESS_DENIED` error that names `system.processes`; while collect holds the lock, `census` gets its report.
- [ ] `doctor::collect_killed_mid_epoch_leaves_a_fault`: a body that no journal row holds, beside a journal row, counts: exit 3.
- [ ] `crates/store/schemas/doctor-1.json` has the severity `warning`; the schema test of `doctor/1` passes.
