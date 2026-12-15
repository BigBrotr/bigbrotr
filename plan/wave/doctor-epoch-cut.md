Title: doctor counts no body that a journal row of a stopped collect holds, and warns epoch-cut with the start of collect as the fix
Type: Task
Labels: critical, correctness
Milestone: v0.2
Lane: store-ops
Depends on: store-epoch-journal

**Goal.** Between a crash of collect in the middle of an epoch and its next start, `doctor` reports the cut epoch as a state of collect with the right fix, not as a broken record with the fix "open an issue"; a body with no sighting and no journal row still fails.

**Context.** #1405: `doctor` gave exit 3 and "open an issue" for the bodies of a cut epoch. With #store-epoch-journal those bodies sit in an `epoch_journal` row until the next start writes their sightings. Spec: docs/spec/cli.md#doctor (`epoch-cut`), docs/spec/data.md#write-chain ("The epoch in flight", the one exception). Code: `crates/store/src/ops/doctor.rs` (`invariants`, `still`, `settle`, `epoch_state`; the second read of #1404), `crates/store/schemas/doctor-1.json`.

**Design.** When no session holds the collect lock and a journal row exists, the second read of `events_without_sighting` leaves out every key that a journal row holds. `doctor` adds one finding with severity `warning` (the open enum gains it, as its description says): key `invariants.events_without_sighting`, detail `collect stopped in epoch <n> after its bodies; its next start writes their <k> sightings`, fix `docker compose start collect`. A warning is not a problem: exit 0 when nothing else fails. While collect holds the lock the wait of #1404 is unchanged. Cases: a journal row whose bodies are not in `events` (nothing to leave out); two journal rows; a body planted with no sighting beside a journal row.

**Acceptance**
- [ ] `doctor::journaled_cut_epoch_is_no_fault`: the collect lock free, a journal row of k bodies with no sighting: `events_without_sighting` 0, one `warning` finding that names the epoch and k, exit 0.
- [ ] `doctor::collect_killed_mid_epoch_leaves_a_fault` still passes with a body that no journal row holds, beside a journal row: it counts, exit 3.
- [ ] `crates/store/schemas/doctor-1.json` has the severity `warning`, and the schema test of `doctor/1` passes.
