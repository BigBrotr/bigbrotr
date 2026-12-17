Title: The writer publishes the time at which the chain took the epoch in flight, so the governor sees a stalled chain
Type: Task
Labels: critical, correctness
Milestone: v0.2
Lane: store
Depends on: #1495

**Goal.** `Writer::chain_running()` gives the receiver that `Governor::new` takes as `chain_running`: the time at which the chain took the epoch in flight, `None` after its acknowledgement.

**Context.** The findings on #611 of 2026-12-13 (from #587) and of 2026-12-17 (from #1388): no writer publishes this time, and PR #1536 gives the governor a channel that never changes, so L reads 0 in a disk stall and the credit rises while no epoch ends. Spec: `docs/spec/flow.md#governor` (input L: "the age of the chain in flight at the tick"; "In a disk stall no part is written"), `docs/spec/flow.md#epoch`. Code: `chain::run` in `crates/store/src/chain.rs`, `Writer` in `crates/store/src/writer.rs`, `Governor::new` in `crates/store/src/governor.rs`. After #1495, whose PR changes the chain.

**Design.** One `watch::Sender<Option<SystemTime>>` in the chain: `Some(time of the take)` when it takes a sealed epoch, kept while the same epoch is sent again after a failure, `None` at the acknowledgement. `Writer::chain_running()` subscribes to it. The time comes from the clock of `chain::Inputs`, so a test moves it. Out of scope: the wiring in collect (#collect-flow-leftovers).

**Acceptance**
- [ ] `chain::running_follows_the_chain`: over 50 epochs of a test writer, each value seen is `Some` between a take and its acknowledgement (the acknowledgement channel and the `batch` rows by SQL are the oracle) and `None` after each acknowledgement and at idle
- [ ] Fault injection: a second session holds `LOCK TABLE batch`, so the epoch transaction of the chain waits: the value keeps the time of the take; with the test clock moved past half an epoch, a `Governor` fed by it reads L above 0.5 and halves the credit (the `governor` row by SQL); after the lock ends, the value is `None` at the acknowledgement
- [ ] Restricted: an epoch that fails and is sent again keeps the time of its first take; a receiver made during the hold reads that time; with every receiver dropped the chain runs on
