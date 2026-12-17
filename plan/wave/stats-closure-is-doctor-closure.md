Title: The statistics day job closes insert days with the closure function of doctor, so no statistics of a day miss the rows of a collect that has not stopped cleanly
Type: Task
Labels: critical, correctness
Milestone: v0.4
Lane: data
Depends on: #688, day-closure-clean-stop

**Goal.** The statistics job and `doctor` close the same insert days by one rule: for collect, day *d* closes only at a collect `batch` row with `ins` > *d* or while the clean-stop mark is set, so no statistics table of *d* misses the sightings that a live collect without its lock session, or the completion of a cut epoch at the next start, writes later.

**Context.** This rewrites #1498, which stated the rule that study #1500 replaced (a journal row with `ins` ≤ *d*, an insert with a chain id) and compared against the tests of #1497; plan PR #1517 closes it. Must-fix 2 of the review of PR #1454: a day closed too early gives statistics of *d* that differ from a rebuild (`docs/EXIT.md#v0.4` row 9). The `DECISIONS.md` row "The day closure takes collect as stopped only after a clean stop". Spec: docs/spec/statistics.md#day-job ("When a day is closed"), docs/spec/statistics.md#clean-stop. #688 builds `jobs::stats::day::closed_days`; #day-closure-clean-stop gives `store::ops::doctor::closed_days` the rule and its tests.

**Design.** `jobs::stats::day` calls `store::ops::doctor::closed_days` and keeps no rule of its own (one path to the result). Out of scope: the table steps (#688); the rule itself (#day-closure-clean-stop).

**Acceptance**
- [ ] `day_job::closure`: the collect lock free and `clean` false: the job does not close *d*, also after the next start completes the journal row of *d*, until a collect `batch` row with `ins` > *d*; it closes *d* at that row, or once the chain ends cleanly.
- [ ] `day_job::journal_completion_equals_rebuild`: an epoch cut on day *d*, collect down past the closure time, then started: every statistics table of *d* equals its rebuild from the record.
- [ ] `day_job::lost_session_equals_rebuild` (fault injection): an epoch sealed on *d*, the writer's backend ended and PostgreSQL refusing its connections past the closure time, then allowed: the job closes *d* only after the writer's batch of *d* + 1, and every statistics table of *d* equals its rebuild.
- [ ] `day_job::closure_is_doctor_closure`: in each case of `doctor::day_closure`, `doctor::lost_session_keeps_day_open` and `doctor::journal_keeps_day_open` (#day-closure-clean-stop), `jobs::stats::day::closed_days` equals `store::ops::doctor::closed_days`.
