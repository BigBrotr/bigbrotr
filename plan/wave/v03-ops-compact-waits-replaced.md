Title: Compaction starts its next rewrite only after the parts that the last one replaced are gone
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store-ops

**Goal.** After an `OPTIMIZE` that rewrote, `compact::run` waits until the replaced parts are gone before the next one, so the peak disk need of a backlog stays at most 1.4 × the largest partition.

**Context.** `docs/spec/data.md#replaced-parts` (the rule, the limits, why: 1.34 × and 651 s measured, #523; about 2 × back to back, #950), its `DECISIONS.md` row, `docs/EXIT.md#v1.0` row 7. Today `crates/store/src/ops/compact.rs` (`run_with`) reads the plan again at once after each rewrite, and reads only active parts. The risk review of 2026-12-21, risk 6, option 1.

**Design.** After `optimize` returned true, the run writes the table, the partition and the end into the checkpoint of its job row `compact`; then `wait_replaced(store, &target)` reads `system.parts` every 10 s, up to 900 s, for the parts it replaced: inactive parts of that table and partition whose `remove_time` is at or before that end (`docs/spec/data.md#replaced-parts`); a pause at a read ends the run with `stopped`. At the limit the run ends: the report gains `replaced_left` (the partition and the bytes still on disk) and the other partitions go to `waiting`. A run first waits for the partition of that checkpoint when its end is less than 900 s old. The test kit passes a short interval and limit. Hostile, race and restricted cases: a merge of the engine that makes a new inactive part in the same partition during the wait (a later `remove_time`: it does not count); a ClickHouse restart during the wait (the run ends with the error, the lock freed); a part held by a running read past the limit. Out of scope: the room rule (1.4 ×, unchanged), the multi-month harness (#v03-gates-multimonth-optimize-chain).

**Acceptance**
- [ ] `compact::waits_for_replaced_parts`: on a test table with `old_parts_lifetime` of a few seconds, two partitions to rewrite: the second `OPTIMIZE` starts after the last replaced part of the first left (`system.query_log`, `system.part_log`)
- [ ] `compact::replaced_wait_limit`: a replaced part that a test query holds past the limit ends the run with `replaced_left` set and the second partition in `waiting`
- [ ] `compact::pause_in_replaced_wait`: a `governor` row with `bulk = pause` written during the wait ends the run with `stopped`, the lock freed
- [ ] `compact::killed_in_replaced_wait` (fault injection): maintain killed during the wait; the next run starts its first `OPTIMIZE` only after the replaced parts of that partition are gone
