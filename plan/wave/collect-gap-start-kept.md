Title: A stop while a relay has an unanswered live gap loses no gap: the live cursor keeps the gap's start
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect, net, store
Depends on: #1263, #577, #595

**Goal.** A live gap that no recovery answered at a stop, clean or not, is asked again from its start after the next start.

**Context.** Finding of #1219 on #528. Rule: `docs/spec/collect.md#live` ("Limits at v0.1, and the kept start of a gap"), step 6 of `#start-stop-crash`, `docs/spec/data.md#postgresql`. `net::actor` keeps the gap start as `gap_from_ms` (`crates/net/src/actor.rs`). collect holds a final row until W covers it (`crates/bigbrotr/src/collect/admit.rs`). #577: v0.2 cursor moves; #595: v0.2 start.

**Design.** One PR (the field alone is dead code).
- net: the `SessionEnd` of a live session or a recovery carries `gap_from_ms` after that end (a time or none).
- store: `CursorMove.pos` becomes `Option<i64>`; `None` writes NULL.
- collect: that value is the row's live cursor move, sent with it in report order, so both commit in one epoch. At start, before the first epoch, if W > 0, one statement sets `pos` = W for each registry relay whose live `pos` is missing or NULL. Step 6 asks from the earliest of W, `pinned` and `pos`, − 120 s.

Out of scope: a gap above a relay's page (#study-live-gap-above-page).

**Acceptance**
- [ ] `collect::kill_during_gap`: after the clean stop each live `pos` is NULL by SQL; while the second start's gap `REQ`s have no `EOSE`, each `pos` is W1 (by SQL after the clean stop); after the third start each relay's gap `REQ` has `since` = W1 − 120 s
- [ ] `collect::kill_during_gap`, with events of `fixtures::synthetic_at` (#1262): each event the relays got while collect was stopped or the first gap waited has a `req` sighting after the third start (truth: the relays' lists)
- [ ] `collect::kill_after_live_drop`: `cut_all` twice, no reconnection gets an `EOSE` (`Hostile::NoEose`); when each live `pos` is the `ended` of the relay's first cut live session by SQL, SIGKILL, and on a second database SIGTERM; after each restart each gap `REQ` has `since` = that `ended` − 120 s
- [ ] `collect::answered_gap_clears_pos`: after the recovery's `EOSE` each live `pos` is NULL by SQL; a clean stop and a start then ask from the new W − 120 s
- [ ] `collect::first_start_asks_no_gap`: on a new database and on one whose `batch` rows all have `w` 0, every live `pos` is missing or NULL by SQL until the first live session ends
- [ ] `chain::cursor_move_to_null`: a move with no position writes NULL in the epoch transaction; `doctor --json`: cursors beyond acknowledged 0
