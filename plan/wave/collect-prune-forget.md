Title: collect forgets the ids of a prune before its next epoch, so a copy that comes back after the prune brings its body
Type: Task
Labels: critical, correctness
Milestone: v0.3
Lane: collect
Depends on: store-prune-forget, #664

**Goal.** After `prune --before` ends `done`, a copy of a removed event that a relay sends again is stored with its body and its sighting, and `doctor` exits 0.

**Context.** The failing case of PR #1493 (#664): a copy committed, the prune to `done`, a second copy: `Known`, 1 sighting, 0 events, `doctor` exit 3. Decision: the `DECISIONS.md` row "A prune that removes bodies is acknowledged by collect". Spec: docs/spec/collect.md#prune-forget, docs/spec/collect.md#start-stop-crash (step 4), docs/spec/data.md#prune ("Re-added rows of a removed month"). Code: the admission loop in `crates/bigbrotr/src/collect/admit.rs` (the fallback read in flight, `Item::Watermark`), `load_map` in `crates/bigbrotr/src/collect/mod.rs`; `dedupe::removed`, `Map::forget` and `Item::Pruned` come from #store-prune-forget.

**Design.** At start, `dedupe::removed(store, 0)` runs before `load_map`, and its highest id goes on the chain before the first copy. Then the 10 s tick reads the rows above the highest id read and sends them to the admission stage. The stage applies a removal only while no fallback read is in flight: it waits for the answer, applies it, then calls `Map::forget(months)` and sends `Item::Pruned(id)`. Cases: a fallback read sent before the drop and answered after it; two prunes read in one tick; a stop between the forget and the next epoch (the next start reads the row again). Out of scope: the wait of the prune (#prune-waits-for-collect), the forms by key.

**Acceptance**
- [ ] `collect::copy_after_prune_stores_its_body`, through the collect role on the engines of compose.yaml with replay relays: an event of 2024-11 from relay A is acknowledged; `prune::before` for 2025-01 ends `done`; relay B sends the event again: `events` holds it once more, its sighting on B is written, `doctor` exits 0, and the `batch` row of the epoch with that copy has `pruned` = the prune id (all by SQL).
- [ ] `collect::start_reads_prune_rows_first`: a prune at step 3 before the start: the first `batch` row of collect has `pruned` = its id, and a copy of a removed id brings its body.
- [ ] `collect::forget_waits_for_the_read_in_flight`: a copy whose fallback read was sent before the drop and answered `found` after it is in an epoch with `pruned` below the prune id; the next copy of that id is `New` (race case).
- [ ] A row at step 2 forgets nothing, and a `prune_log` row of another form is skipped with one log line (hostile and restricted case: collect reads as its own user and writes no `prune_log` row).
