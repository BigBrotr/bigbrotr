Title: The end of prune --before waits until collect has forgotten the removed ids before it deletes the sightings whose event is gone
Type: Task
Labels: critical, correctness
Milestone: v0.3
Lane: store-ops
Depends on: store-prune-forget, #664

**Goal.** When a prune reaches `done`, no sighting of a removed month lacks its body, also for a copy that collect's map judged `Known` after the drop: the end waits for collect's acknowledgement of the prune.

**Context.** PR #1493 (#664) builds the end: it waits for collect's epoch in flight at the drop, then deletes with a lightweight delete the sightings of the removed months whose event is gone. The review of 15:58Z showed that a map entry calls a removed id `Known` for 48 h after each copy, so that wait is too short. Decision: the `DECISIONS.md` row "A prune that removes bodies is acknowledged by collect". Spec: docs/spec/collect.md#prune-forget (step 4), docs/spec/data.md#prune-restart. Code: `torn` and `settle` in `crates/store/src/ops/prune.rs` and `crates/store/src/ops/doctor.rs`.

**Design.** `torn` waits until a `batch` row with `writer = 'collect'` has `pruned` at or above the row's `id`, or no session holds the collect lock; the bound stays 300 s, then exit 1 with the row `running`. Then the delete, as today. The delete names only the partitions of the removed months. Spec change: docs/spec/data.md#prune-restart, the end row and the bullet "The order keeps the record readable" name this wait. Cases: collect starts during the wait; collect stops during it; a kill during the wait. Out of scope: the map and the column (#store-prune-forget), collect's read (#collect-prune-forget).

**Acceptance**
- [ ] `prune::known_copy_at_the_drop`: with the collect lock held by the test and a writer with the real `Map`, a `Known` copy of a removed id is committed after step 3; the end waits; after a `batch` row with `pruned` = the id, the row is `done`, `sightings_without_event` is 0 and `doctor` exits 0 (by SQL).
- [ ] `prune::waits_for_the_prune_ack`: epochs acknowledged with `pruned` 0 do not end the wait; with the bound set to 0 the prune exits 1 and the row stays `running`; `finish_running` after an acknowledgement ends it `done`.
- [ ] Fault injection: killed during the wait, `finish_running` waits again and ends `done` with both invariants 0; with no collect lock it does not wait.
- [ ] The delete of the end touches only the partitions of the removed months: the parts of the other `sightings` partitions keep their names (`system.parts` before and after).
