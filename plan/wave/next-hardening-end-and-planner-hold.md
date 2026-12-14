Title: tools/next starts a Hardening issue only at the end of its stage, never by the fill, and counts a next-stage planner run as a worker in flight
Type: Task
Milestone: v0.1
Locks: process, docs
Depends on: #1249

**Goal.** `tools/next` applies two rules of the order of starts (`DECISIONS.md`, "Plan ahead, start the earliest stage first and fill the free workers from the next one", (3) and (5)) that #1249 does not build: a Hardening issue is work for the end of its stage, and a next-stage study or `replan` line holds its worker until the planner run ends.

**Context.** The fill started #607 (Hardening v0.2: store-ops) on 2026-12-14; it was closed with its boxes 2 and 3 not run. A Hardening issue's `Depends on:` misses a later leftover of its lane. `actions()` counts FLIGHT without studies. Until this merges the coordinator applies both rules by hand.

**Design.** In `tools/next`:
- A Hardening row that would be READY is `held  <- end of stage: #N ...` while another open issue of its lane is in its stage (same milestone, or that place); never in the fill of (5).
- A FLIGHT study of place start stage + 1 with no open PR that closes it counts as one in flight; else a study counts none.
- `docs/LOOP.md`, row `replan`: for a line of place start stage + 1 the coordinator claims the issue for the planner run and removes the assignee when the run ends; the claimed issue is FLIGHT and has no `replan` line.

Out of scope: the order of #1249; the boxes of a Hardening issue; `.claude/agents/`.

**Acceptance**
- [ ] `tools/next --self-test`, case "hardening at the end": start stage v0.1; a READY "Hardening v0.1: a" is `held  <- end of stage: #N` while an open v0.1 issue of lane `a` (on its `Depends on:` line or not), or a v0.2 issue of lane `a` with place v0.1, exists; with both closed it starts
- [ ] Same case: with free workers, a READY "Hardening v0.2: b" with no other open v0.2 issue of lane `b` is not on the `start` line at start stage v0.1, and starts at start stage v0.2
- [ ] Case "next-stage planner run", start stage v0.1: a claimed study of place v0.2 with no open PR counts one more in flight on the `start` line; with its PR open, with `needs-time` and no assignee, or with place v0.1, none
- [ ] Same case: a claimed `blocked` issue of place v0.2 counts one in flight and has no `replan` line; `tools/profile --check --offline` exits 0
