Title: tools/next starts issues one stage at a time: only a wait label lets the starts pass an issue, and each blocked issue with no PR has its planner line
Type: Task
Milestone: v0.1
Locks: process, docs

**Goal.** `tools/next` starts issues by the order of starts (`DECISIONS.md`, "Plan ahead, start one stage at a time"), with the wait labels `needs-time` and `needs-owner`.

**Context.** `plan()` starts any milestone and reads `blocked` one way; `AGENTS.md` labels an owner wait `blocked` (#1198). Words: `docs/LOOP.md` 1,275 of 1,300, `AGENTS.md` 890 of 900.

**Design.** In `tools/next`, by the row:
- `needs-time` makes a row `blocked  <- label needs-time`; a row with a wait label does not move.
- A row that would be READY with a place after the start stage is `held  <- stage <start stage>`, in no lane queue, with no `study` line (with a result: #next-study-result). RED, `correctness` and the v1.0 `Run:` issues do not change.
- `replan  #N  <- label blocked, no PR`: each row with `blocked`, no wait label, no open PR, dependency or replacement (#1148), not FLIGHT, a place up to the start stage; none while a "Plan restructure" PR is open.

`tools/longrun` removes `needs-time` and `blocked` at a study job's result line. `docs/LOOP.md`: steps 6 and 7; the `study` row sets `needs-time`. `AGENTS.md`: the implementer labels its issue `needs-owner`; its owner issue ends with `gh issue edit <N> --remove-label needs-owner`. Out of scope: the Close lines; #later-wait-ends.

**Acceptance**
- [ ] `tools/next --self-test`, case "one stage": with a v0.1 issue in flight, a READY v0.2 issue is `held  <- stage v0.1`; RED, a v0.2 `correctness` issue, a READY v1.0 `Run:` issue and a v0.3 issue a v0.1 issue waits for start
- [ ] Same case: v0.1 issues that each have a wait label (with or without `blocked`), or wait only for such issues, let the v0.2 issue start, with no `replan` line; one with `blocked` alone holds it and has `replan  #N  <- label blocked, no PR`
- [ ] Same case: no `replan` line for a place after the start stage, for `blocked` with an open `Study:` on `Depends on:`, or while a "Plan restructure" PR is open; a READY v0.2 study has its `study` line only at start stage v0.2
- [ ] `tools/longrun --self-test`: a study job's result line removes both labels; `docs/LOOP.md`, `AGENTS.md` and the `tools/next` docstring name both wait labels; `tools/profile --check --offline` exits 0
- [ ] The PR body has `tools/next` before and after, and `gh issue list --label needs-time`: #1040, #1164, each `Study:` that had `blocked` and no PR
