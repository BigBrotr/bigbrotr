Title: tools/next starts issues one stage at a time: only a wait label lets the starts pass an issue, and each blocked issue with no PR has its planner line
Type: Task
Milestone: v0.1
Locks: process, docs
Depends on: owner-label-needs-time

**Goal.** `tools/next` prints a start only by the order of starts (`DECISIONS.md`, "Plan ahead, start one stage at a time"); `tools/longrun` and `docs/LOOP.md` use `needs-time`.

**Context.** `plan()` makes an issue READY in any milestone and reads `blocked` as one state. `docs/LOOP.md`: 1,275 of 1,300 words.

**Design.** The row defines place, "can move" and start stage. In `tools/next`:
- `needs-time` makes a row `blocked  <- label needs-time`.
- A row that would be READY with a place after the start stage is `held  <- stage <start stage>` and fills no lane queue; a study then has no `study` line (with a result: #next-study-result). RED rows, `correctness` rows and the `Run:` issues of v1.0 do not change.
- `replan  #N  <- label blocked, no PR`: each row with `blocked`, no `needs-time`, not FLIGHT, a place up to the start stage; the bottleneck among such places; none while a "Plan restructure" PR is open.

`tools/longrun` removes `needs-time` and `blocked` at the result line of a study job. `docs/LOOP.md`: steps 6 and 7; the `study` row adds `needs-time`; one planner run takes every `replan` line. Out of scope: the Close lines; a wait that no tool ends (#later-wait-ends).

**Acceptance**
- [ ] `tools/next --self-test`, case "one stage at a time": with a v0.1 issue in flight, a READY v0.2 issue is `held  <- stage v0.1`; a RED row, a v0.2 `correctness` issue and a READY v1.0 `Run:` issue are on the `start` line; a v0.3 issue that a v0.1 issue waits for is READY
- [ ] Same case: when each open v0.1 issue has `needs-owner` or `needs-time`, or waits only for such issues, the v0.2 issue is on the `start` line; a v0.1 issue with `blocked` alone and no PR holds it again and has the line `replan  #N  <- label blocked, no PR`
- [ ] Same case: no `replan` line names an issue with a place after the start stage, and none for `blocked` while a "Plan restructure" PR is open; a READY v0.2 study has its `study` line only at start stage v0.2
- [ ] `tools/longrun --self-test`: a study job's result line removes both labels; `docs/LOOP.md` and the docstring of `tools/next` name the start stage and `needs-time`; `tools/profile --check --offline` exits 0
- [ ] The PR body has `tools/next` before and after, `gh issue list --label needs-time`: #1040, #1164, each `Study:` issue that had `blocked` and no PR
