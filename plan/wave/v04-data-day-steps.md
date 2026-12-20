Title: The job per insert day builds the day pass once and runs each table step in its order, each checkpoint behind its rows
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data
Depends on: v04-data-jobs-runner, v04-schema-stats-tables

Replaces: #688

**Goal.** For each closed insert day the job builds the working tables once, runs each table step in the fixed order under its job lock, and commits each checkpoint after its rows, so that a crash or a failed step never counts a row twice or loses one.

**Context.** `docs/spec/statistics.md#day-job`: the day pass into `day_pairs`, `day_events`, `day_new` (SQL in the section) with `{removed_ev}` and `{removed_sg}` from `prune_log`, rows of a removed month marked `readded`; the order (`active_authors` after `author_day`; `follows`, `relay_list`, `write_relay_span` after `current`; `relay_declared` after `relay_list` and `author_relay`); one job lock per table; a failed step sets `state = 'failed'`, keeps `done_ins`, and the others go on; a table with no `derived` row is built by a rebuild. `#checkpoint` (`derived_state` first, then `derived` in PostgreSQL, the authority), `#new`, `#no-sighting`, `#wide-day`. Which days are closed is #1580's (`store::ops::doctor::closed_days`). The monthly tables: #v04-data-monthly-runner. maintain calls the job: #v04-app-maintain-jobs.

**Design.** `jobs::stats::day::{pass, run}`: `run(store, now)` takes the closed days, and for each day not yet done builds the pass and runs the steps. A step is one SQL file of `crates/jobs/sql/` with its predecessors; the table issues add their steps on this contract. Out of scope: the closure rule (#1580), table SQL, the replay rules and the roll-up (#707), rebuilds (#v04-data-rebuild-run), the monthly runner.

**Acceptance**
- [ ] `day_job::pass_is_restartable` (fault injection): the process killed during the day pass, then run again, gives working tables equal to one clean pass; a row of a month in `prune_log` (`keep`) is marked `readded`
- [ ] `day_job::checkpoint_behind_rows` (fault injection): the PostgreSQL commit of a step refused for real (revoked right); `done_ins` does not move, the step runs again on the next check, and its table equals one clean run
- [ ] `day_job::failure_isolated`: one step that fails sets `state = 'failed'` on its table only; the steps after it in the order wait, the others reach L
- [ ] `day_job::steps_in_order`: on a fixture with every predecessor of the order, `system.query_log` shows each step after its predecessors, and each table holds one day once, by the test's own count
- [ ] Part of `docs/EXIT.md#v0.4` row 9: Crash drill with the statistics
