Title: tools/next starts a Hardening issue only at the end of its stage, never by the fill, and counts a next-stage planner run as a worker in flight
Type: Task
Milestone: v0.1
Locks: process, docs
Depends on: #1249

**Goal.** `tools/next` applies two rules of the order of starts (`DECISIONS.md`, "Plan ahead", (3) and (5)) that #1249 does not build: a Hardening issue starts only at the end of its stage, and a next-stage planner run holds its worker.

**Context.** On 2026-12-14 (#607), 7 of the 8 open Hardening issues of v0.2 miss 19 open issues of their lanes on `Depends on:`. In PR #1282 (#1249, head ab3f0d7) `docs/LOOP.md` has 1,298 of 1,300 words.

**Design.** In `tools/next`:
- A Hardening issue waits for each other open issue of its lane with its milestone, or with that milestone as place: `blocked  <- end of stage: #N`; it moves only through them. Alone, with its place in the next stage: `held  <- stage <start stage>`.
- A FLIGHT next-stage study with no open PR that closes it counts one in flight.
- A `replan` line that takes a free worker says `claim`. `docs/LOOP.md`, row `replan`: the coordinator then assigns the issue (FLIGHT, as in #1282: one in flight, no line) and removes the assignee when the planner run ends.
- The docstring has both rules and today's name of the row.

Out of scope: the order of #1249; `.claude/agents/`.

**Acceptance**
- [ ] `tools/next --self-test`, case "hardening at the end", start stage v0.1: a ready "Hardening v0.1: a" is `blocked  <- end of stage: #N` while an open v0.1 issue of lane `a` not on its `Depends on:` line, or a v0.2 issue of lane `a` with place v0.1, exists, and starts with both closed
- [ ] Same case: with #N under `needs-time` and no other v0.1 issue that can move, the start stage is v0.2; with free workers, a ready "Hardening v0.2: b", the only open v0.2 issue of lane `b`, is `held  <- stage v0.1` at start stage v0.1 and starts at v0.2
- [ ] Case "next-stage planner run", start stage v0.1: a claimed study of place v0.2 with no open PR counts one more in flight on the `start` line; with its PR open, queued (`needs-time`, no assignee), or of place v0.1 or v0.3, none
- [ ] Same case: the `replan` line of a `blocked` issue of place v0.2 has `claim`, of place v0.1 not; the `replan` row of `docs/LOOP.md` has the claim and the removal of the assignee when the planner run ends; `tools/profile --check --offline` exits 0
