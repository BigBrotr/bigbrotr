Title: While history has work left, a month of the monthly jobs runs again at most once every 7 days
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data
Depends on: #1995, #2123

**Goal.** During a backfill a grown month runs again at most once every 7 days, and once history has no work left at the next run, so the monthly tables cost a bounded amount and never stop for good.

**Context.** `docs/spec/statistics.md#monthly` and `#monthly-hold` (the rule, and why a bound: a relay that is always down, or a recovery window that waits for its session, keeps `history_done` below `history` on a running installation; one run of `overlap` on the densest test corpus month took 9.9 s and 12.8 GB, measured); the `DECISIONS.md` row "The day pass fills its working tables in slices". The runner and `monthly::due`: #1995. History has work left: the `collect` part of the `governor` row, `relays.history` and `relays.history_done` (`bigbrotr_core::doc::CollectRelays`, written by collect at its 10 s tick, `docs/spec/flow.md#status`), read through the store as `store::governor::go_ahead` reads the row. Risk 5 of 2026-12-21. #2123 (the design of the statistics jobs) keeps or replaces this design.

**Design.** `monthly::due` gains one input, `history_busy`, read once per run: true when the row is at most 30 s old and its `collect` part says `history_done < history`; false with no row, an older row, or no `collect` part. While it is true, a grown month is due only when its last run is at least 7 days old; the first run of a month after it ends is never held. Hostile, race and restricted cases: a `collect` part that does not parse (not busy, and a warning); history that ends between two runs (every grown month is due at the next); a month removed by `keep` while it waits (`#month-kept`). Out of scope: a hold of the day job.

**Acceptance**
- [ ] `monthly::waits_while_history_works`: with a fresh `collect` part of `history_done < history`, a month at +5% pairs that ran 2 days ago is not due, one that ran 8 days ago is due, and a month that just ended is due
- [ ] `monthly::down_relay_bounded`: a fixture with one relay always down and one recovery window waiting (`history_done` = `history` − 1 for 30 simulated days): a month that grows every day runs again every 7 days, 4 times, never more
- [ ] `monthly::stale_row_no_hold`: with a row older than 30 s, or a part that does not parse, a grown month is due at once; once the part says `history_done = history`, every grown month is due, oldest first
