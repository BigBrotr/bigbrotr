Title: doctor counts no body that a journal row of a stopped collect holds, and warns epoch-cut with the start of collect as the fix
Type: Task
Labels: critical, correctness
Milestone: v0.2
Lane: store-ops
Depends on: store-epoch-journal

**Goal.** Between a crash of collect inside an epoch and its next start, `doctor` reports the cut epoch as a state of collect with the right fix, not as a broken record; a body with no sighting and no journal row still fails, and no body of a running insert is counted.

**Context.** #1405: `doctor` gave exit 3 and "open an issue" for the bodies of a cut epoch. With #store-epoch-journal those bodies sit in an `epoch_journal` row until the next start writes their sightings. Spec: docs/spec/data.md#writer-stopped, docs/spec/cli.md#doctor (`epoch-cut`, code 497), docs/spec/data.md#write-chain ("The epoch in flight"). Code: `crates/store/src/ops/doctor.rs`.

**Design.** The wait before the second read of `events_without_sighting` ends at a newer `batch` row of collect, or when the writer of collect has stopped: no session holds the collect lock and `system.processes` shows no query whose id starts with `chain:<database>:`. `doctor` reads it only while the lock is free, inside the same 300 s bound; such an insert still running at the bound is `epoch-in-flight`. A read that fails is never "stopped": the engine's error is the error of `doctor` (`store_exit` in `crates/bigbrotr/src/main.rs` already maps code 497 to `store-privilege`, exit 2). When the writer has stopped and a journal row exists, the second read leaves out every key that a journal row holds, and `doctor` adds one finding with severity `warning`: key `invariants.events_without_sighting`, detail `collect stopped in epoch <n> after its bodies; its next start writes their <k> sightings`, fix `docker compose start collect`. Cases: a journal row whose bodies are not in `events`; two journal rows.

**Acceptance**
- [ ] `doctor::journaled_cut_epoch_is_no_fault`: the collect lock free, a journal row of k bodies with no sighting: `events_without_sighting` 0, one `warning` finding that names the epoch and k, exit 0.
- [ ] `doctor::waits_for_a_running_chain_insert`: the lock free and an `events` INSERT with the chain id still running on the server: `doctor` counts only after it ended, and the count is that of the ended insert.
- [ ] `doctor::no_processes_read_is_an_error`: the lock free and a ClickHouse user with `SELECT` on the database only: no report, the engine's `ACCESS_DENIED` error that names `system.processes`; beside a collect that holds the lock the same user gets its report.
- [ ] `doctor::collect_killed_mid_epoch_leaves_a_fault` still passes with a body that no journal row holds, beside a journal row: it counts, exit 3.
- [ ] `crates/store/schemas/doctor-1.json` has the severity `warning`, and the schema test of `doctor/1` passes.
