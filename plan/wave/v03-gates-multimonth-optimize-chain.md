Title: The multi-month test measures the chain during an OPTIMIZE FINAL of a month that the sync writes into, and its backlog waits for replaced parts
Type: Feature
Milestone: v0.3
Lane: gates

**Goal.** The report of `gates/multimonth/run` says how much one `OPTIMIZE FINAL` of a hot month slows the write chain of a history sync, and its backlog rewrites as maintain does (each after the parts that the last one replaced are gone), so that EXIT v1.0 row 7 judges the measured disk rule and the plan learns whether compaction must avoid a month that history has open.

**Context.** `docs/spec/code.md#load-report`, row `multimonth`: the new measures `optimize_hot_s`, `optimize_chain_p95_ms`, `before_chain_p95_ms`, `rewrites_over_replaced`; `docs/spec/code.md#load-test`, row "Many months"; `docs/EXIT.md#v1.0` row 7 (at most 1.4 ×, the wait, the chain p95 reported; above 1 s a plan PR adds a rule to `docs/spec/data.md#compaction`); `docs/spec/data.md#replaced-parts`. Today the backlog step runs one `OPTIMIZE` after the other, and the sync step runs no `OPTIMIZE`. The run of the row is #950 (study, v0.2) and #2089 (v1.0). The risk review of 2026-12-21, risk 6, option 2.

**Design.** In the sync step, once half of the sync rows are written, one `OPTIMIZE TABLE events PARTITION <m> FINAL` of the month with the most sync rows, beside the sync, in the background of the harness; the chain p95 of the epochs while it runs and of as many epochs just before it. In the backlog step, after each `OPTIMIZE`, the wait of `docs/spec/data.md#replaced-parts` (every 10 s, at most 900 s), counted in `rewrites_over_replaced` when it was cut. Hostile, race and restricted cases: the `OPTIMIZE` that ends before the sync (the report says so and the p95 covers its epochs only); a pause of the engines during it (its epochs are not measured, as now); an `OPTIMIZE` that the engine refuses for room (reported, the run goes on). Out of scope: the run itself (#950, #2089), the held-out check (#owner-multimonth-script).

**Acceptance**
- [ ] `gates/multimonth/run --self-test` writes a report with `optimize_hot_s`, `optimize_chain_p95_ms` and `before_chain_p95_ms`, the `OPTIMIZE` in `system.query_log` between the first and the last sync epoch, and its partition the month with the most sync rows
- [ ] The same report holds `rewrites_over_replaced` = 0, and the run log shows the wait before each backlog `OPTIMIZE` but the first
- [ ] `gates/multimonth/run --self-test` passes as before (`tools/gate full` runs the harness check)
