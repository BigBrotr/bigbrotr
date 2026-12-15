Title: Study: how history ends at the oldest event of a relay with since = "all"
Type: Task
Milestone: v0.2

**Goal.** One `DECISIONS.md` row says how history stops at the oldest event of a relay with `since = "all"`, before the v0.2 close settles the meaning of `sessions`.

**Context.** `docs/spec/collect.md#history-asks`: with `"all"` the bottom of a relay's range is `created_at` 0. The plan (#575) gives each month above it as a window, and the `REQ` walk sends `since` = the bottom of its window (`crates/net/src/walk.rs`), so no page says nothing is older. Measured on one bucket of the test corpus (1/16 of its events, 2026-12-15): the 8,708 relay URLs with at least 1,000 copies have a median of about 636 months between `created_at` 0 and their oldest event; 4,864 of them have a month with no copy between their oldest and newest event (an upper bound); 1,554 of 12,101 relay URLs hold a copy older than 2020-11. With 2 history months open at once and 10 min to close a window, about 680 months take over 50 hours, each a session row per relay. Real data: the corpus; the relays of the NIP-66 feed.

**Design.** Read only. On the feed relays: the answer to `REQ {"until": T, "limit": 1}` with T = 2020-11-01 and T below the relay's oldest event of the corpus (an event, an empty `EOSE`, a `CLOSED`, silence), and to `COUNT {"until": T}` on the relays that serve NIP-77. On every bucket of the corpus: the empty months per relay. Depth: `scale` medium. Options:
- A: nothing: every month down to 0.
- B: an end page. After an `ok` session that found nothing, one `REQ {"until": bottom − 1, "limit": 1}` as a `req` session from 0 to that bottom. An empty page with its spot check ends it `ok` and covers down to 0. An event closes it there; history goes on at that month. It needs a sample for a stretch that no open window holds.
- C: the same request with no session. No event: history asks nothing below until the next probe; the windows stay `unknown`. An event skips no month.
- D: for `nip77` relays only, a `COUNT {"until": T}` of 0.

Out of scope: the count `history_done` (#collect-stage-summary): it follows the rule of the row.

**Acceptance**
- [ ] A comment of at most one page (options table, measured numbers) and a draft PR "Plan decision: how history ends at the oldest event of a relay" with the `DECISIONS.md` row
