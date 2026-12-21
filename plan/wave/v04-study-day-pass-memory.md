Title: Study: in how many parts must a month of the day pass be cut so that a backfill day fits the job memory limit at memory 11GB and 6GB
Type: Task
Milestone: v0.4

**Goal.** A measured `DECISIONS.md` row gives N, the parts of a `created_at` month in the day pass (`docs/spec/statistics.md#day-slices`), as a rule of the ClickHouse share, so that a backfill day fits the memory limit of a job statement at the default and the smallest `memory`, before #1987, #1994 and #1995 are built.

**Context.** The risk review of 2026-12-21, risk 5, and the review of PR #2102: a backfill day of the NIP-77 phase touches about 91 M keys of 40 B (4 to 7 GB as a hash set, estimate). History keeps its newest months open together (`docs/spec/collect.md#scheduler`, rule 2: at most 4 from v0.3), so such a day puts 23 to 91 M keys in one month: 0.9 to 3.6 GB before the hash overhead, against the job limit of 1.83 GB at `memory = "11GB"` and 0.80 GB at `"6GB"` (a third of the share, `docs/spec/flow.md#jobs-limits`). The generator: `gates/density/month.sh` (#523). One `overlap` month took 12.8 GB (measured): the slices of #698.

**Design.** A probe in `gates/day-pass/` (lane gates, kept), on engines of its own. Case 1, as the scheduler makes it: about 91 M new keys in 2 and in 4 history months (the newest), plus the current and the previous month at the live rate, with the sightings per id of the test corpus (the profile of `gates/density/month.sh`). Case 2, an import: 100 M ids spread over 85 months. For each, the three `INSERT`s of the day pass and one `overlap` month, under `max_memory_usage` at the job limit of `"11GB"` and `"6GB"`; it prints, per option and limit, the peak memory, the time and whether the statement passed. Options:
- A: the whole day in one statement each.
- B: one statement per `created_at` month (N = 1).
- C: B, with each month in N parts by `cityHash64(id) % N`; N measured where every part fits.

Depth: `scale` medium. Threshold: the smallest N, as a rule of the share, with which every part of both cases passes at both limits; fallback: the row names the limit that holds and the `memory` floor of the statistics jobs, for a plan PR. Also: the slice size of `overlap` that fits the job limit (#698).

**Acceptance**
- [ ] A comment of at most one page (options table, measured numbers) and a draft PR "Plan decision: day pass memory" with the `DECISIONS.md` row
