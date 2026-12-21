Title: The monthly jobs hold the runs again of a month while history has work left, and run each grown month once when it ends
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data
Depends on: #1995

**Goal.** During a backfill the monthly runner does not run a month again at each +1% of its pairs: it waits while history has work left and then runs each grown month once, oldest first, so that a backfill of months does not run each monthly table over every month many times.

**Context.** `docs/spec/statistics.md#monthly` and `#monthly-hold` (the rule, and why: 85 to 170 days of backfill at 5 MB/s, `docs/spec/deploy.md#sizing`; one run of `overlap` on the densest test corpus month took 9.9 s and 12.8 GB, measured); the `DECISIONS.md` row "The day pass fills its working tables one `created_at` month at a time". The runner and `monthly::due`: #1995. History has work left: the `collect` part of the `governor` row, `relays.history` and `relays.history_done` (`bigbrotr_core::doc::CollectRelays`, written by collect at its 10 s tick, `docs/spec/flow.md#status`), read through the store as `store::governor::go_ahead` reads the row; or rows in the PostgreSQL table `wanted`. The risk review of 2026-12-21, risk 5.

**Design.** `monthly::due` gains one input, `history_busy`, read once per run: true when the row is at most 30 s old and its `collect` part says `history_done < history`, or `wanted` holds a row; false with no row, an older row, or no `collect` part. A run again waits while it is true; the first run of a month after it ends never waits. Hostile, race and restricted cases: a `collect` part that does not parse (counted as not busy, and a warning), history that ends between two runs (every grown month is due at the next), a month removed by `keep` while it waits (`#month-kept`). Out of scope: a hold of the day job.

**Acceptance**
- [ ] `monthly::waits_while_history_works`: with a fresh `collect` part of `history_done < history`, a month at +5% pairs is not due, and a month that just ended is due
- [ ] `monthly::runs_once_after_history`: once the part says `history_done = history` and `wanted` is empty, each grown month is due once, oldest first
- [ ] `monthly::stale_row_no_hold`: with a row older than 30 s, or a part that does not parse, nothing waits
