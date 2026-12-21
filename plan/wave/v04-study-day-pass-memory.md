Title: Study: does the day pass of a backfill day fit the job memory limit at memory 11GB and 6GB, whole and by month
Type: Task
Milestone: v0.4

**Goal.** A measured `DECISIONS.md` row says how the day pass is cut so that a backfill day fits the memory of a job statement at the default and the smallest `memory`, before #1987, #1994 and #1995 are built.

**Context.** The risk review of 2026-12-21, risk 5: the `IN` set of the pass holds every key that the day touched; in the NIP-77 phase about 91 M keys of 40 B, 4 to 7 GB as a hash set (estimate), against a ClickHouse share of 5.49 GB at `memory = "11GB"` and 2.39 GB at `"6GB"` (`docs/spec/config.md#shares`). A pass that fails holds every table at that day. The measured days had 10.5 M new ids (`docs/spec/statistics.md#day-job`). The decided cut: one `created_at` month at a time (`#day-slices` and its `DECISIONS.md` row). The limit of a job statement: a third of the share (`docs/spec/flow.md#jobs-limits`, #v03-schema-jobs-workload). The generator: `gates/density/month.sh` (#523). One `overlap` month took 12.8 GB (measured): the slices of #698.

**Design.** A probe in `gates/day-pass/` (lane gates, kept), on engines of its own: one insert day of 100 M ids spread over 85 months as a backfill spreads them (more in the newest months), with the sightings per id of the test corpus (the profile of `gates/density/month.sh`); the three `INSERT`s of the day pass, and one `overlap` month, each under `max_memory_usage` at the job limit and at the whole share of `"11GB"` and `"6GB"`. Depth: `scale` medium, measured on the development host (an upper bound, `docs/spec/flow.md#epoch`). Options:
- A: the pass of the day in one statement each (today's text before this plan).
- B: one statement per `created_at` month (the decided cut).
- C: B, with a month above its limit cut again by a hash of `id`.

Threshold: B when every month slice fits the job limit at `"6GB"`; else C with the number of parts per month from the share; fallback: the row names the limit that holds and the `memory` floor of the statistics jobs, for a plan PR. Also: the slice size of `overlap` that fits the job limit (#698).

**Acceptance**
- [ ] A comment of at most one page (options table, measured numbers) and a draft PR "Plan decision: day pass memory" with the `DECISIONS.md` row
- [ ] `gates/day-pass/run` prints, for A, B and C and each limit, the peak memory, the time and whether the statement passed
