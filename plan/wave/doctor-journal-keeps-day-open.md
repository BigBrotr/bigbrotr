Title: A stopped collect keeps day d open while an epoch_journal row has ins at or below d, or an insert with a chain id still runs
Type: Task
Labels: critical, correctness
Milestone: v0.3
Lane: store-ops
Depends on: #621, store-epoch-journal

**Goal.** No closed insert day gets rows after its closure: the sightings that the next start of collect writes from a journal row keep their day open until they are written, so `invariant_day` never stores a count that the completion would have fixed.

**Context.** Must-fix 2 of the review of PR #1454: collect cut at 23:59 UTC on day d, down past 00:15; the closure took a free lock as a stopped writer and closed d; the start then wrote k sightings with `ins = d`, and the stored `events_without_sighting` of d stayed k. Spec: docs/spec/statistics.md#day-job ("When a day is closed"), docs/spec/data.md#writer-stopped, docs/spec/data.md#write-chain ("What each check costs"). #621 builds `store::ops::doctor::closed_days`; the day job of v0.4 (#688) closes days by the same rule.

**Design.** In `closed_days`, collect counts as stopped only when no session holds its lock, `store::chain_inserts_running` (#store-chain-ids) is 0, and no `epoch_journal` row has `ins` ≤ d. An error of that read (code 497) is the error of the call and closes no day. A query of another user is no insert of the chain, whatever its id starts with. Out of scope: the statistics steps (v0.4).

**Acceptance**
- [ ] `doctor::journal_keeps_day_open`: the collect lock free and a journal row with `ins = d`: day d is not closed; after the completion deletes the row, d is closed and its `invariant_day` row of `events_without_sighting` is 0.
- [ ] The same test with the lock free, no journal row and an `events` INSERT with the chain id still running: day d closes only after that insert ended; with a user that cannot read `system.processes`, `closed_days` returns the error and no day closes; a query of `reader` with the id `chain:<database>:events` keeps no day open.
- [ ] With no journal row and no insert with a chain id running, a free lock still closes day d at once: `doctor::day_closure` of #621 passes unchanged.
