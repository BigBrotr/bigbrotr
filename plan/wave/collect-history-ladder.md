Title: A relay whose history sessions fail waits on the failure ladder before the plan asks it again, so the window of a down relay closes
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect

**Goal.** `collect::scheduler` keeps a failure ladder per relay for its history sessions: while its wait runs, a relay is not in the plan's relays, so a down relay holds no history month open.

**Context.** `plan::next` (`crates/bigbrotr/src/collect/scheduler/plan.rs`, `dev` 3c1de01; no caller before #collect-scheduler-runs) gives a relay with an uncovered gap a session at each 30 s step (lines 124-145), closes a window only after 600 s with no session (101), and opens at most 2 history months (163-165). A history dial follows no failure ladder (`crates/net`: the live loop only): when it fails, the session ends `interrupted` with `t_from = t_to`. So a down relay gets up to 2,880 sessions a day and its window never closes; 2 such relays in 2 history months stop every new history month.

**Design.** `scheduler/ladder.rs`, no clock, no I/O: per relay, the count and the first time of a run of failures.
- A failure: a session that `Assign::History` started ends `interrupted` with an empty written window (a failed dial, a lost socket, silence; a NEG session that `scheduler::fetch` ends so, #collect-scheduler-rules). A live recovery is none.
- `core::retry::failure(count, time since the first, spread)` gives the wait (`docs/spec/collect.md#backoff`); while it runs, the relay is not in the relays given to `plan::next`.
- A history session that covers a window ends the run; any other end changes nothing.
- A relay that leaves the registry loses its entry.

Out of scope: the host pause (#collect-scheduler-runs), the violation wait (#1287).

**Acceptance**
- [ ] `ladder::down_relays_free_months`: `plan::next` in 30 s steps over 2 h: A and B fail every session at once, each with its gap in its own history month; C has its gap in a third. Both windows close, C gets its `History`, A and B get at most 16 each. With no ladder, as on `dev`: 240 each, no close, none for C
- [ ] `ladder::relay_returns`: after 12 failures a session that covers a window ends the run: the relay is in the plan's relays, and its next failure waits the first step
- [ ] `ladder::waits_match_retry`: a proptest over session ends and clock steps against a model that folds them with `core::retry::failure`: a relay is out exactly while its wait runs, also past 1 h and 24 h; `ok`, `refused`, `budget`, `violation` and a live recovery add no failure; hostile: a relay that never covers a window never ends its run
