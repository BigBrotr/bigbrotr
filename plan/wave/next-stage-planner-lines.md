Title: tools/next gives the free workers to the issues, studies and replan lines of the next stage in one order
Type: Task
Milestone: v0.1
Locks: process, docs
Depends on: #1249, owner-next-stage-slot

**Goal.** `tools/next` applies (5) of the order of starts (`DECISIONS.md`, PR #1278) to studies and `replan` lines too: after every start of the start stage, the free workers go to the READY issues, studies and `replan` lines whose place is the next stage, in the order of (3); never a later place.

**Context.** Leftover of #1249, whose box 3 gives no `replan` line to a place after the start stage (the row before PR #1278); the spec answer on PR #1282 keeps that box as built. After #1249, `actions()` picks the bottleneck and `label blocked, no PR` rows up to the start stage only (`mine`), and gives a next-stage study a slot only after every start, next-stage issues included (`nearby`). Whether a next-stage study or `replan` line holds its slot after its start: the answer of #owner-next-stage-slot, in the merged row.

**Design.** In `actions()`: the next-stage READY issues, READY studies and `replan` rows (bottleneck, `label blocked, no PR`, a closed replacement) form one list, `critical`, then `blocks N`, then number, cut at the free workers. With reading (B): a claimed next-stage study with no PR counts in flight, and `docs/LOOP.md` assigns the issue of a next-stage `replan` line while its planner runs. Out of scope: the start stage, the Close lines.

**Acceptance**
- [ ] `tools/next --self-test`, case "next stage, planner lines": start stage v0.1, a v0.2 issue with `blocked` alone and no PR has `replan  #N  <- label blocked, no PR` when a worker slot is left after every v0.1 start, and no line when none is left; a v0.3 one never has a line
- [ ] Same case: the bottleneck line and the `replaced by #M, which is closed` line follow the same rule
- [ ] Same case: one free worker, a READY v0.2 issue that blocks 1 and a READY v0.2 study that blocks 5: the study has its line and the issue is not on the `start` line
- [ ] Same case: 12 workers, 11 issues in flight, a claimed v0.2 study with no PR and a READY v0.2 issue: the issue is on the `start` line with reading (A) of the merged row, and `start   nothing` with (B)
- [ ] `tools/next` (docstring and comments) and `docs/LOOP.md` name the row by its merged name; `tools/profile --check --offline` and `tools/gate fast` exit 0
