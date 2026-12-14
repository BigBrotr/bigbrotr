Title: The moves of one cursor are written in the order they were reported: an earlier answer never clears a later gap start
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect, store
Depends on: collect-gap-start-kept, #590

**Goal.** No final row passes an earlier one that moves the same cursor, from the actor's report to the commit.

**Context.** `docs/spec/flow.md#move-order`, `#cold-wait`. Since #collect-gap-start-kept the live `pos` depends on the order of its moves. Two waits can change it: `Stage::held` (`crates/bigbrotr/src/collect/admit.rs`) sends a row that W covers past an earlier held row of its relay, and the cold wait of #590 has no order. Report order is not the order of `ended`: the pause limit ends a live session in the past. The failing case: `pos` t1, a clear and `pos` t2 of one relay, released in another order, leave NULL, and a stop then loses the gap from t2.

**Design.**
- collect: the stage sends the final rows of one relay in report order: a row waits while an earlier row of its relay is held, also when W covers its own `ended`.
- store: a held row goes out only after each row sent before it that moves the same cursor, also when its own wait is over. The merge of #577 and the chain keep the order.

Out of scope: a sequence number per move.

**Acceptance**
- [ ] `admit::final_rows_keep_order`: two final rows of one relay, the second with the earlier `ended`, W between the two: the stage sends the first, then the second, at an advance of W and at the drain of a stop; a row of another relay does not wait for them
- [ ] `chain::held_moves_keep_order`: final rows of one relay with `pos` t1, a clear, then `pos` t2 with the earliest `ended`, held by the cold wait and released in one epoch, leave `pos` = t2 by SQL; the rows `pos` t1 and a clear leave NULL
- [ ] `chain::held_moves_keep_order`, the same three rows when the third's own wait ends first (`pinned` moves past its `ended`, not past the clear's): `pos` is not t2 by SQL before the clear is written, and is t2 after; a held history row of the relay does not hold a live row
- [ ] `chain::moves_never_go_back`: over 200 random epochs with failed steps and held rows, each change with its own value, the committed value of each cursor column never goes back to an earlier change (truth: the test's list), and after the last epoch, with no row held, it is the last change sent; sessions beyond data and cursors beyond acknowledged stay 0
