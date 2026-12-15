Title: The day closure takes collect as stopped only after its clean stop, so no closed insert day gets rows from a collect that lives without its lock session or from the completion of a cut epoch
Type: Task
Labels: critical, correctness
Milestone: v0.3
Lane: store-ops
Depends on: #621, #1495, collect-clean-stop

Replaces: #1497

**Goal.** No closed insert day gets rows after its closure: for collect, day *d* closes only at a collect `batch` row with `ins` > *d* or while the clean-stop mark is set, and `doctor` checks every open day.

**Context.** Study #1500; must-fix 2 of the review of PR #1454 (the work of #1497, which this replaces). The `DECISIONS.md` row "The day closure takes collect as stopped only after a clean stop". Spec: docs/spec/statistics.md#day-job and docs/spec/statistics.md#clean-stop, docs/spec/data.md#write-chain ("What each check costs"). A free lock misses a live writer whose retry takes the lock again and writes its epoch of day *d*, and an epoch whose session ends after its lock check (its `sessions` step comes up to 2 s after `sightings`). `store::ops::doctor::closed_days` of #621; the mark of #collect-clean-stop.

**Design.** In `closed_days`, collect has stopped only when `Store::collect_clean()` is true; no read of the collect lock, of `system.processes` or of `epoch_journal` for collect. An import keeps its job-lock rule. An error of the read is the error of the call and closes no day. `doctor` runs the two checks for each day after the last closed day, not only today. Out of scope: the statistics job (#1498 calls this function).

**Acceptance**
- [ ] `doctor::day_closure` (#621, with the mark): day *d* stays open while collect has no `batch` row with `ins` > *d*, with the lock held or free and `clean` false; it closes at that row, or once its chain ends cleanly.
- [ ] `doctor::lost_session_keeps_day_open` (fault injection): an epoch sealed on day *d* (the clock of the test), the writer's backend ended and PostgreSQL refusing its connections: *d* stays open with the lock free; connections allowed again, the writer writes that epoch and one of *d* + 1: *d* closes, and its stored invariants equal `doctor --full`.
- [ ] `doctor::journal_keeps_day_open`: a writer dropped after the `events` step of an epoch of *d* (its journal row stays): *d* stays open; a new writer runs `complete_journal` (#1495) and commits a batch of *d* + 1: *d* closes with `events_without_sighting` 0.
- [ ] `doctor::open_days_checked`: *d* − 1 and *d* open, a sighting without event seeded on *d* − 1: `doctor` exits 3 from the direct check.
- [ ] Restricted: as a ClickHouse user with no grant on `system.processes`, `closed_days` closes *d* after a clean stop.
