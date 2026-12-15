Title: A relay whose history sessions fail or end violation waits before the plan asks it again, so its window closes
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect

**Goal.** `collect::scheduler` keeps the history wait of `docs/spec/collect.md#backoff`: a relay whose wait runs is not in the plan's relays, so its window closes. Not claimed: a dial held in `Table::admit` (TCP refused) keeps its month up to 1 h.

**Context.** `plan::next` (`crates/bigbrotr/src/collect/scheduler/plan.rs`; no caller before #collect-scheduler-runs) gives a relay with an uncovered gap a session at each 30 s step, closes a window only after 600 s with no session, and opens at most 2 history months. No wait follows a failed history dial or a `violation` end. So such a relay gets up to 2,880 sessions a day and its window never closes; 2 of them stop every new history month.

**Design.** `scheduler/ladder.rs`, no clock, no I/O: per relay, a run of failures (count, first time) and one of violations (count). Input: each end of an `Assign::History` session: its status, covered or not, and whether a close of its own relay's connection ended it.
- A failure: it covers nothing and ends `interrupted` by such a close: the actor's end (a failed dial, a lost socket, silence), or an `unsent` id of its own relay. Wait: `core::retry::failure(count, time since the first, spread)`.
- A violation: it ends `violation`. Wait: `core::retry::violation(count, spread)`.
- A covering session ends both runs; any other end changes nothing.
- A relay that leaves the registry loses its entry.

**Acceptance**
- [ ] `ladder::down_relays_free_months`: `plan::next` in 30 s steps over 2 h: A and B fail every session at once, each with its gap in its own history month; C has its gap in a third. Both windows close, C gets its `History`, A and B get at most 16 each. With no ladder, as on `dev`: 240 each, no close, none for C
- [ ] `ladder::violating_relays_free_months`: the same with `violation` ends: at most 4 each
- [ ] `ladder::relay_returns`: after 12 failures and 3 violations a covering session ends both runs: the relay is in the plan's relays, and its next failure or violation waits the first step
- [ ] `ladder::waits_match_retry`: a proptest over session ends and clock steps against a model that folds them with `core::retry`: a relay is out exactly while a wait runs, also past 1 h and 24 h; no failure: `ok`, `refused`, `budget`, `violation`, unserved ids, an `unsent` id of another holder, a live recovery; hostile: a relay that never covers a window never ends its run
