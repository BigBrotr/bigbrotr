Title: History asks no window below the first month that keep keeps
Type: Feature
Labels: critical
Milestone: v0.4
Lane: collect
Depends on: #1991

**Goal.** With `keep` set, collect never asks history for a month that `keep` removes or will remove next, also not on a relay added later, so that a small disk does not fetch, store and remove the same old months again each round.

**Context.** `docs/spec/collect.md#history-asks` (the first point: the start of the first month that `keep` keeps) and `docs/spec/config.md#keep` (the bullet on history); the `DECISIONS.md` row "`keep` bounds history". The first kept month: `jobs::io::keep::plan(store, keep, now)` of #1991, the same value that `config check` prints (#1993). The plan of history: `crates/bigbrotr/src/collect/scheduler/plan.rs` (`left`: `since`, the depth limit, the stops); its inputs are built in `crates/bigbrotr/src/collect/history.rs`. The prune pause and the restart after it: `docs/spec/collect.md#prune-pause`. The risk review of 2026-12-21, risk 6, option 3.

**Design.** `plan::Inputs` gains `keep_from`, the start of the first kept month, or 0 with `keep = "off"` or a size not reached; `left` takes the larger of `since` and `keep_from` as the bottom. collect reads it at its start, after each prune pause and once an hour. A read that fails keeps the last value (0 at the start), and a warning. Hostile, race and restricted cases: a size that is reached during a run (the next hourly read raises the bottom; open windows below it close at their next page); a `keep` changed by a restart; `since` above `keep_from`. Out of scope: the round itself (#1991), the lines of `config check` (#1993).

**Acceptance**
- [ ] `plan::keep_bounds_history`: with `keep = "18 months"`, `left` gives no window below the first kept month, for a relay of the start and for a relay added later
- [ ] `plan::keep_size_bounds_history`: with a size not yet reached the bottom is `since`; once reached, the first kept month
- [ ] `scheduler::keep_round_then_history` (real engines): after a keep round removes a month and collect restarts from the pause, no `sessions` row of history covers that month, and `doctor` exits 0
