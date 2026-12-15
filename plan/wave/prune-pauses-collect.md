Title: prune --before removes bodies only while collect is paused and its writer has stopped, so no copy judged before the drop lands after it
Type: Task
Labels: critical, correctness
Milestone: v0.3
Lane: store-ops
Depends on: #664, #1494

**Goal.** A `prune --before` that ends `done` leaves no sighting without its body: also beside a running collect, a collect killed with an insert in flight, and a restored record.

**Context.** The `Spec conflict:` of PR #1493 (#664); the plan review of PR #1503. Decision: the `DECISIONS.md` row "A prune that removes bodies pauses collect". Spec: docs/spec/collect.md#prune-pause (steps 1, 3), docs/spec/data.md#writer-stopped, docs/spec/data.md#postgresql ("Prune pause"), docs/spec/data.md#prune-restart. Code: `crates/store/src/ops/prune.rs` (#664), `Store::collect_locked`, `store::chain_inserts_running` (#1494).

**Design.** The step runner of every form takes `pg_advisory_lock(hashtext('prune_pause'))` on a session of its own before step 2 and frees it after the end; `finish_running` too. `prune::pause_held(store)`: whether a session holds that key (the `pg_locks` read of `collect_locked`); collect reads it (#collect-pauses-for-prune). Then the prune waits until `collect_locked` is false and `chain_inserts_running` is 0, bound 300 s; at the bound it frees the lock and exits 1 naming collect, the row at its step. This replaces the wait of #664 for the epoch in flight. The delete of the end stays (a crash between step 3 and the end) and names only the removed partitions. Spec change: docs/spec/data.md#prune-restart: steps 2 to the end run inside the pause. Out of scope: collect's pause and resume (#collect-pauses-for-prune); a live collect whose lock session ended (study #1500).

**Acceptance**
- [ ] `prune::pauses_collect`: a test writer holds the collect lock and an unacknowledged epoch with a `Known` copy of a 2024-11 id; `prune --before 2025-01` drops nothing while the lock is held (`system.parts`), and drops after the writer acknowledges and frees it; `done`, both invariants 0, `doctor` exit 0.
- [ ] `prune::waits_for_a_killed_insert` (race): the lock free, a `sightings` INSERT of 2024-11 with the chain id still running after its client died: the drop comes after it ended; both invariants 0 at `done`.
- [ ] `prune::pause_after_a_restore` (hostile): the newest `prune_log` row removed, as an older backup leaves it; the next prune reuses that id, pauses a lock holder as above, and ends `done` with both invariants 0.
- [ ] Fault injection: a holder that never frees the lock, bound 0 s: exit 1 naming collect, `prune_pause` free, every partition kept, the row at step 0; the prune killed while it waits: `pause_held` false at once; `finish_running` later ends `done`.
- [ ] Restricted: as `collect` and `census`, `prune` exits 2 before it takes `prune_pause`; another advisory key and a lock of an ended session read as not held.
