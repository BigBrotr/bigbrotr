Title: A stop before the answer of a live recovery loses no gap: the relay's live cursor keeps the start until the EOSE
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect, store
Depends on: #1263, #577, #595

**Goal.** A relay whose recovery `REQ` had no `EOSE` at a stop is asked again from the start of that gap after the restart, not from the new W.

**Context.** Finding of #1219 on #528: in `collect::kill_during_gap` W passes the first W while the gap `REQ` waits, so the next start asks from the new W − 120 s. Allowed at v0.1, closed at v0.2: `docs/spec/collect.md#live` ("Limits at v0.1, and the kept start of a gap"), start step 6 of `#start-stop-crash`, `docs/spec/data.md#postgresql` (live `cursor.pos`). `store::writer::CursorMove` has `pos: i64`; the epoch transaction upserts it (`crates/store/src/pg/mod.rs`). #577: cursor moves in the v0.2 chain; #595: the v0.2 start path; #1263: gap events in the process tests.

**Design.** Lane store: `CursorMove.pos` becomes `Option<i64>`; `None` writes NULL. Lane collect: at start, before the first epoch, one statement writes W into every NULL live `pos`. collect keeps each relay's `pos` in memory. The final row of a live session carries a move to its `ended` when `pos` is NULL. The final row of a recovery with `pages` = 1 carries a move to NULL, unless a live session of the relay ended after the recovery was asked. Start step 6 asks from the earliest of W, `pinned` and `pos`, − 120 s. Out of scope: a gap with more events than the relay's page (the "Open" line of `docs/spec/collect.md#live`).

**Acceptance**
- [ ] `collect::kill_during_gap`: after the third start each replay relay gets one gap `REQ` with `since` = W1 − 120 s (W1 read by SQL before the second start); while it has no `EOSE`, the live `pos` is W1
- [ ] `collect::kill_during_gap`, with events of `fixtures::synthetic_at` (#1262): every event the relays got while collect was stopped or the first gap waited has a `req` sighting after the third start; the relays' event lists are the source of truth
- [ ] `collect::kill_after_live_drop`: the relays cut every socket (`cut_all`), the reconnection gets no `EOSE` (`Hostile::NoEose`), collect gets SIGKILL; after the restart each relay's gap `REQ` has `since` = the `ended` of its cut live session − 120 s
- [ ] `collect::answered_gap_clears_pos`: after the `EOSE` of the recovery each relay's live `pos` is NULL by SQL; a clean stop and a start then ask from the new W − 120 s
- [ ] `chain::cursor_move_to_null`: a move with no position writes NULL in the epoch transaction, and `doctor --json` has cursors beyond acknowledged 0
