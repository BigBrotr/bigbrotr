Title: Study: how history ends at the oldest event of a relay with since = "all"
Type: Task
Milestone: v0.2

**Goal.** One `DECISIONS.md` row says how history stops at the oldest event of a relay with `since = "all"`, before the v0.2 close settles the meaning of `sessions`.

**Context.** `docs/spec/collect.md#history-asks`: with `"all"` the bottom of a relay's range is `created_at` 0. The plan (#575) gives each month above it as a window, and the `REQ` walk sends `since` = the bottom of its window, so no page says nothing is older. Measured on 1/16 of the test corpus: the 8,708 relay URLs with at least 1,000 copies have a median of 636 months below their oldest event; 4,864 of them have an empty month between their oldest and newest event (an upper bound); 1,554 of 12,101 relay URLs hold a copy older than 2020-11. Cost of A: at 2 history months and 600 s per window close, 684 months take at least 57 h after a fresh start, with `sockets` as the bottleneck; sweeping relays come first in rule 3; one session row per relay and month (13.2 M at 19,286 URLs).

**Design.** Read only. On the feed relays: the answer to `REQ {"until": T, "limit": 1}` with T = 2020-11-01 and T below the relay's oldest event (an event, an empty `EOSE`, a `CLOSED`, silence), and to `COUNT {"until": T}` on the `nip77` relays. On every bucket of the corpus: the empty months per relay. Depth: `scale` medium. Options:
- A: nothing: every month down to 0.
- B: an end page. After an `ok` session that found nothing, one `REQ {"until": bottom − 1, "limit": 1}` as a `req` session from 0 to that bottom. An empty page with its spot check ends it `ok` and covers down to 0. An event closes it there; history goes on at that month. It needs a sample for a stretch that no open window holds.
- C: the same request with no session. No event: history asks nothing below until the next probe; the windows stay `unknown`. An event skips no month.
- D: for `nip77` relays only, a `COUNT {"until": T}` of 0.

Out of scope: the count `history_done` (#collect-history-stops).

**Acceptance**
- [ ] A comment of at most one page (options table, measured numbers) and a draft PR "Plan decision: how history ends at the oldest event of a relay" with the `DECISIONS.md` row and, for B, C or D, the issue file of lane `collect`
