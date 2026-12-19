Title: Load test rows 1 to 5, row 3 included, pass with the governor of #587 and the disk guards of #610 in collect, and no guard fired
Labels: critical
Milestone: v0.2
Lane: store
Depends on: #587, #591, #518, #604, #610, #549, v02-loadtest-row3

Replaces: #1101

**Goal.** The load test runs collect with the governor of #587 wired in (#591) and the disk guards of #610 active (`disk_free_min` from the configuration of #549), so the governor and disk guard parts of `docs/EXIT.md#v0.2` rows 1 and 2 are checked on the real stack. Leftovers of #587 and #610: their last boxes need collect, the configuration key and the load test harness, which are not built yet.

**Context.** `docs/EXIT.md#v0.2` rows 1 and 2, `docs/EXIT.md#load-test` row 3 (credit settles within 5 min inside 25%, parts < 600, 0 delayed or rejected inserts), `docs/spec/flow.md#governor`, `docs/spec/flow.md#disk`, `docs/spec/flow.md#give-up-order` (steps 5 and 6). Rewrite of #1101 by the restructure of #1372: row 3 has no history before #v02-loadtest-row3 (`docs/spec/code.md#load-row3`), so this issue waits for it; its first box of #1101 is here two boxes, one per exit row. Critical (lane store): the oracle is row 0 (second box), the fault injection is load test row 4. The PR says `Closes #1101`. Merged into #1101 by the owner, 2026-12-14: #1110 (the same load test run; one PR, one review).

**Acceptance**
- [ ] Part of `docs/EXIT.md#v0.2` row 1: Load test rows 1 to 5, `memory = "24GB"`, `connections = "auto"` (3,600) (`v0.2-loadtest.sh`) pass with this governor, including load test row 3 (`docs/EXIT.md#load-test`: credit settles within 5 min inside 25%, parts < 600, 0 delayed or rejected inserts)
- [ ] Part of `docs/EXIT.md#v0.2` row 2: Load test row 0 after each step and in rows 3 to 5 (`v0.2-loadtest.sh`) passes with this governor
- [ ] Part of `docs/EXIT.md#v0.2` row 1: Load test rows 1 to 5, `memory = "24GB"`, `connections = "auto"` (3,600) (`v0.2-loadtest.sh`) passes with the guards active and no guard fired
