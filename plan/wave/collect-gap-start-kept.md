Title: A stop while a relay has an unanswered live gap loses no gap: the live cursor keeps the gap's start
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect, net, store, store-ops
Depends on: #1263, #577, #595

**Goal.** A live gap unanswered at any stop is asked again from its start after the next start.

**Context.** Finding of #1219 on #528. `docs/spec/collect.md#live` ("Limits at v0.1") and `#start-stop-crash`, `docs/spec/data.md#postgresql`, `docs/spec/flow.md#cold-wait`. `gap_from_ms`: `net::actor`. #577: cursor moves; #590: `pinned` moves; #595: start. store-ops: `CursorMove` literals (`code.md#compile-rule`).

**Design.**
- net: the `SessionEnd` of a live session or a recovery carries `gap_from_ms` after that end (a time or none); other sessions (history, a live `REQ`'s early row) carry no change.
- store: a cursor move holds a `pos` change and a `pinned` change, each keep, set or clear. The epoch merges moves of one cursor per column and writes only changed columns. Whichever of this issue and #590 merges second builds on this form.
- collect: the change is the cursor move of its final row, in its chain item: same epoch, same cold wait. At start, before the first epoch, if W > 0, one statement sets each missing or NULL live `pos` to W. Step 6 asks from the earliest of W, `pinned` and `pos`, − 120 s.

Out of scope: a gap above the page (#study-live-gap-above-page).

**Acceptance**
- [ ] `collect::kill_during_gap`: after the clean stop each live `pos` is NULL by SQL; while the second start's gap `REQ`s wait, each is W1; after the third start each gap `REQ` has `since` = W1 − 120 s
- [ ] `collect::kill_during_gap`, events of `fixtures::synthetic_at` (#1262): each event sent while collect was stopped or the first gap waited has a `req` sighting after the third start (truth: the relays' lists)
- [ ] `collect::kill_after_live_drop`: `cut_all` twice, no `EOSE` (`Hostile::NoEose`); when each live `pos` is the relay's first cut `ended` by SQL, SIGKILL (a second database: SIGTERM); after the restart each gap `REQ` has `since` = that `ended` − 120 s
- [ ] `collect::answered_gap_clears_pos`: after the recovery's `EOSE` each live `pos` is NULL by SQL; a clean stop and a start ask from the new W − 120 s
- [ ] `collect::first_start_asks_no_gap`: on a new database and on one with only `w` 0 `batch` rows, each live `pos` is missing or NULL by SQL until a live session ends
- [ ] `chain::cursor_move_to_null`: a `pos` clear writes NULL; a live `pos` change and a `pinned` clear of one relay in one epoch, in both orders, both commit by SQL; a `pinned`-only move keeps `pos`; `doctor --json`: cursors beyond acknowledged 0
