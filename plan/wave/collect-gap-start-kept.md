Title: A stop while a relay has an unanswered live gap loses no gap: the live cursor keeps the gap's start
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect, net, store, store-ops
Depends on: #1263, #577, #590, #595

**Goal.** A live gap unanswered at any stop is asked again from its start after the next start.

**Context.** Finding of #1219. `docs/spec/collect.md#live` ("Limits at v0.1"), `#start-stop-crash`, `docs/spec/data.md#postgresql`, `docs/spec/flow.md#cold-wait` (#590). PR #1295 (#577; head 4ddd66e, not merged): `CursorMove { pos: Option<i64>, pinned: Pinned::{Keep, Set, Clear}, wanted }`, merged and written per column (the later change wins). store-ops: `CursorMove` literals (`code.md#compile-rule`).

**Design.**
- net: the `SessionEnd` of a live session or recovery carries `gap_from_ms` after that end (time or none); other sessions (history, the early row) carry no change.
- store: new is only a `pos` clear (`None` keeps): it writes NULL and merges like a set.
- collect: the change rides in its final row's chain item: same epoch, same cold wait. Before the first epoch, if W > 0, one statement sets each live `pos` to the earliest of W, `pinned` and `pos`; step 6 asks from it − 120 s.

Out of scope: a gap above the page (#study-live-gap-above-page); release order (#cursor-moves-keep-order).

**Acceptance**
- [ ] `collect::kill_during_gap`: after the clean stop each live `pos` is NULL by SQL; while the second start's gap `REQ`s wait, each is W1; after the third start each gap `REQ` has `since` = W1 − 120 s, but p − 120 s, and `pos` = p, for a relay given `pinned` = p < W1 by SQL
- [ ] `collect::kill_during_gap`, events of `fixtures::synthetic_at` (#1262): each event sent while collect was stopped or the first gap waited has a `req` sighting after the third start (truth: the relays' lists)
- [ ] `collect::kill_after_live_drop`: `cut_all` twice, no `EOSE` (`Hostile::NoEose`); when each live `pos` is the relay's first cut `ended` by SQL, SIGKILL (a second database: SIGTERM); after each restart each gap `REQ` has `since` = that `ended` − 120 s
- [ ] `collect::answered_gap_clears_pos`: after the recovery's `EOSE` each live `pos` is NULL by SQL; a clean stop and a start ask from the new W − 120 s
- [ ] `collect::first_start_asks_no_gap`: on a new database and on one with only `w` 0 `batch` rows, each live `pos` is missing or NULL by SQL until a live session ends
- [ ] `chain::cursor_move_to_null` (on #577's merge): a `pos` clear writes NULL; a live `pos` change and a `pinned` clear of one relay in one epoch, in both orders, both commit by SQL; a `pinned`-only move keeps `pos`; `doctor --json`: cursors beyond acknowledged 0
