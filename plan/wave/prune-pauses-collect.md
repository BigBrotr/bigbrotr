Title: prune --before removes bodies only while collect is paused and its writer has stopped, so no copy judged before the drop lands after it
Type: Task
Labels: critical, correctness
Milestone: v0.3
Lane: store-ops
Depends on: #664, #1494, store-collect-fence

**Goal.** A `prune --before` that ends `done` leaves no sighting without its body, also beside a running collect, one that lost its lock session, and one killed with an insert in flight. A prune that cannot pause collect changes nothing.

**Context.** PR #1493 (#664); plan PR #1503. `DECISIONS.md`: the rows of the pause and of the collect fence. Spec: docs/spec/collect.md#prune-pause, docs/spec/data.md#writer-stopped, docs/spec/data.md#prune-restart. Code: `crates/store/src/ops/prune.rs`, `store::chain_inserts_running` (#1494), `Store::fence_collect` (#store-collect-fence).

**Design.** Under the lock `prune`, before the row of step 0, the step runner of every form that removes events takes `pg_advisory_lock(hashtext('prune_pause'))` on its own session, calls `fence_collect()`, then waits until `collect_locked` is false and `chain_inserts_running` is 0 (300 s, then exit 1 with no `prune_log` row). `finish_running` does the same before a step, and at the bound returns the error and leaves the row. `prune::pause_held(store)` reads the key in `pg_locks`. This replaces the wait of #664 for the epoch in flight; the delete of the end stays and names only the removed partitions. The prune never takes the collect lock. Spec change: docs/spec/data.md#prune-restart. Out of scope: the unlock before `done` (#prune-proves-its-pause); collect's side (#collect-pauses-for-prune); study #1500.

**Acceptance**
- [ ] `prune::pauses_collect`: a test writer holds the collect lock and an unacknowledged epoch with a `Known` copy of a 2024-11 id: `prune --before 2025-01` writes no `prune_log` row and drops nothing (`system.parts`) until the writer acknowledges and frees the lock; then `done`, `doctor` exit 0.
- [ ] `prune::waits_for_a_killed_insert` (race): the lock free, a `sightings` INSERT with the chain id still running after its client died: the drop comes after it ended.
- [ ] `prune::fences_a_writer_without_its_session` (hostile): the test ends the backend of a writer's lock (`pg_terminate_backend`) when `pause_held` is true; the writer asks nothing until `done`, then commits a `Known` copy of a removed id: `CollectFenced`, no row written. The same after a prune killed after step 2, before `finish_running`.
- [ ] `prune::give_up_writes_no_row` (fault injection): a holder that never frees the lock, bound 0 s: exit 1 naming collect, `prune_pause` free, no `prune_log` row, every partition kept, `doctor` exits 0 and counts both invariants. Killed while it waits: `pause_held` false at once. A `running` row at step 2: `finish_running` returns the error, the row unchanged; with the lock free, `done`.
- [ ] Restricted: as `collect` and `census`, `prune` exits 2 before it takes `prune_pause` or writes the token; another advisory key reads as not held.
