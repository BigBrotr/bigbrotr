Title: Study: do the slices of the day pass fit the memory limit of a job statement at memory 11GB and 6GB, and is 400 B a key the right slice value
Type: Task
Milestone: v1.0
Depends on: #1994

**Goal.** A measured `DECISIONS.md` row says whether the slices of the day pass (`docs/spec/statistics.md#slices`: at most K rows, K = the jobs memory ÷ 400 B) fit the memory limit of a job statement at the default and the smallest `memory` on a backfill day, with the measured bytes per key on real rows, and, if not, the next cut as a rule of the ClickHouse share. Harden phase: no feature waits for it.

**Context.** The risk review of 2026-12-21, risk 5, and the lead's change of that day (build first), and the design of the statistics jobs of that day: a key of the pass took 150 to 220 B on a synthetic month of 29.6 M rows (measured), so a backfill day of 91 M keys is 13 to 20 GB as one set, and one `created_at` month of it, 23 to 91 M keys (history keeps up to 4 months open together, `docs/spec/collect.md#scheduler`, rule 2), does not fit the job limit of 1.83 GB at `memory = "11GB"` or 0.80 GB at `"6GB"` (a third of the share, `docs/spec/flow.md#jobs-limits`) either. So the pass cuts by rows. A slice that does not fit fails the pass with code 241 and the statistics wait at that day. The pass: #1994. The generator: `gates/density/month.sh` (#523).

**Design.** A probe in `gates/day-pass/` (lane gates, kept), on engines of its own, runs the pass of #1994. Case 1, as the scheduler makes it: about 91 M new keys in 2 and in 4 history months, plus the current and the previous month at the live rate, with the sightings per id of the test corpus. Case 2, an import: 100 M ids spread over 85 months. For each, at the job limit of `"11GB"` and `"6GB"`, it prints the peak memory, the time and whether each statement passed. Options:
- A: slices of at most K rows, K = the jobs memory ÷ 400 B, as built.
- B: each month in N parts by `cityHash64(id) % N`; N measured where every part fits.
- C: another divisor than 400 B, the largest where every slice fits.

Depth: `scale` medium. Threshold: A where it passes; else the simplest of B and C that passes both cases at both limits, as a rule of the share; fallback: the row names the `memory` floor of the statistics jobs, for a plan PR.

**Acceptance**
- [ ] A comment of at most one page (options table, measured numbers) and a draft PR "Plan decision: day pass memory" with the `DECISIONS.md` row
