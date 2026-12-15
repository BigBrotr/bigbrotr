Title: The day job closes insert days with the one closure function of doctor, so a journaled epoch keeps its day open for the statistics too
Type: Task
Labels: critical, correctness
Milestone: v0.4
Lane: data
Depends on: #688, doctor-journal-keeps-day-open

**Goal.** The statistics job and `doctor` close the same days by the same rule: a stopped collect keeps day d open while an `epoch_journal` row has `ins` ≤ d or an insert with a chain id still runs, so no statistics table of d misses the sightings that the next start of collect writes.

**Context.** Must-fix 2 of the review of PR #1454: a day closed before the completion of a cut epoch gives statistics of d that differ from a rebuild (v0.4 exit row 9). Spec: docs/spec/statistics.md#day-job ("When a day is closed"), docs/spec/data.md#writer-stopped. #688 builds `jobs::stats::day::closed_days`; #doctor-journal-keeps-day-open gives `store::ops::doctor::closed_days` the journal rule.

**Design.** `jobs::stats::day` calls the closure function of store-ops and keeps no rule of its own (one path to the result). Out of scope: the table steps.

**Acceptance**
- [ ] `day_job::closure` also holds day d open with the collect lock free and a journal row with `ins = d`, and closes d after the completion deletes the row.
- [ ] `day_job::journal_completion_equals_rebuild`: an epoch cut on day d, collect down past the closure time, then started: every statistics table of d equals its rebuild from the record.
- [ ] `day_job::closure_is_doctor_closure`: in each case of the closure tests of this issue and of #doctor-journal-keeps-day-open, `jobs::stats::day::closed_days` equals `store::ops::doctor::closed_days`.
