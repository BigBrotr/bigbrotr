Title: History asks no window below the bottom that keep sets, and the bottom stays up after a removal
Type: Feature
Labels: critical
Milestone: v0.4
Lane: collect
Depends on: #1991

**Goal.** With `keep` set, collect never asks history for a month that `keep` removed or announced, also not on a relay added later and not after a removal brings the data below a size, so that a small disk does not fetch, store and remove the same old months again each round.

**Context.** `docs/spec/collect.md#history-asks` (the first point: the bottom that `keep` sets) and `docs/spec/config.md#keep` (the bullet on history); the `DECISIONS.md` row "`keep` bounds history". The bottom is the latest of the first month that a duration keeps, the month after the newest month that a `prune_log` row with `what = 'keep'` removed, and the month after the announced month (the job row `keep`, `docs/spec/data.md#postgresql`); stored rows only. The parsed value and `plan`: `jobs::io::keep` (#1991). The plan of history: `crates/bigbrotr/src/collect/scheduler/plan.rs` (`left`); its inputs are built in `crates/bigbrotr/src/collect/history.rs`. The prune pause: `docs/spec/collect.md#prune-pause`. The risk review of 2026-12-21, risk 6, option 3, and the review of PR #2102 (a bottom from the size would fall to 0 after each removal).

**Design.** `plan::Inputs` gains `keep_from`, the bottom above, 0 with `keep = "off"` and no `keep` row; `left` takes the larger of `since` and `keep_from` as the bottom. collect reads it at its start, after each prune pause and once an hour. A read that fails keeps the last value (0 at the start), and a warning. Hostile, race and restricted cases: a month announced during a run (the next hourly read raises the bottom; open windows below it close at their next page); a `keep` changed by a restart; `since` above `keep_from`. Out of scope: the round itself (#1991), the lines of `config check` (#1993).

**Acceptance**
- [ ] `plan::keep_bounds_history`: with `keep = "18 months"`, `left` gives no window below the first kept month, for a relay of the start and for a relay added later
- [ ] `plan::keep_size_stays_after_removal`: with a size, no `keep` row gives the bottom `since`; an announced month raises it; after the removal, with the data below the size, it stays above the removed month
- [ ] `scheduler::keep_round_then_history` (real engines): after a keep round removes a month and collect restarts from the pause, no `sessions` row of history covers that month, and `doctor` exits 0
