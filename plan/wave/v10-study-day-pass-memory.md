Title: Study: does one created_at month of a backfill day fit the memory limit of a job statement of the day pass at memory 11GB and 6GB
Type: Task
Milestone: v1.0
Depends on: v04-data-day-pass-slices

**Goal.** A measured `DECISIONS.md` row says whether the month slices of the day pass (`docs/spec/statistics.md#day-slices`) fit the memory limit of a job statement at the default and the smallest `memory` on a backfill day, and, if not, the next cut as a rule of the ClickHouse share. Harden phase: no feature waits for it.

**Context.** The risk review of 2026-12-21, risk 5, and the lead's change of that day (build first: the month slices are plain design). A backfill day of the NIP-77 phase touches about 91 M keys of 40 B (4 to 7 GB as a hash set, estimate). History keeps up to 4 months open together (`docs/spec/collect.md#scheduler`, rule 2), so one month of such a day can hold 23 to 91 M keys: 0.9 to 3.6 GB before the hash overhead, against the job limit of 1.83 GB at `memory = "11GB"` and 0.80 GB at `"6GB"` (a third of the share, `docs/spec/flow.md#jobs-limits`). A month that does not fit fails the pass with code 241 and the statistics wait at that day. The pass: #v04-data-day-pass-slices. The generator: `gates/density/month.sh` (#523).

**Design.** A probe in `gates/day-pass/` (lane gates, kept), on engines of its own, runs the pass of #v04-data-day-pass-slices. Case 1, as the scheduler makes it: about 91 M new keys in 2 and in 4 history months, plus the current and the previous month at the live rate, with the sightings per id of the test corpus. Case 2, an import: 100 M ids spread over 85 months. For each, at the job limit of `"11GB"` and `"6GB"`, it prints the peak memory, the time and whether each statement passed. Options:
- A: one month per statement, as built.
- B: each month in N parts by `cityHash64(id) % N`; N measured where every part fits.
- C: each month in ranges of `created_at` days of at most K keys, as the monthly jobs cut a month.

Depth: `scale` medium. Threshold: A where it passes; else the simplest of B and C that passes both cases at both limits, as a rule of the share; fallback: the row names the `memory` floor of the statistics jobs, for a plan PR.

**Acceptance**
- [ ] A comment of at most one page (options table, measured numbers) and a draft PR "Plan decision: day pass memory" with the `DECISIONS.md` row
