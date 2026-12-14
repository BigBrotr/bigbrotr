Title: Owner: a study or replan line of the next stage takes a free worker to start; does it hold that slot until its planner run ends (PR #1278)?
Type: Task
Labels: needs-owner
Milestone: v0.1

**Goal.** The row of PR #1278 says if a study or a `replan` line whose place is the stage right after the start stage holds its worker slot while its planner run goes on, or only needs a free slot to start.

**Context.** Your answer of 2026-12-14 on PR #1278, reading 3: "Studies and `replan` lines of the next stage need a free worker, like its issues". The review of head 4041c08 (must-fix 1) finds two readings: row 20 and `ROADMAP.md:56` say a study takes no worker slot, and (5) says "like its issues", and an issue holds its slot while in flight. Example: 12 workers, 11 in flight, a READY v0.2 study S, then a READY v0.2 issue I. Turn T: S takes the free slot. Turn T+1, the planner still on S: (A) I starts; (B) nothing starts. PR #1282 (#1249) builds (A). #next-stage-planner-lines builds the reading that the merged row gives.

**Design.** Two options:

| Option | What `tools/next` reads | Cost | Risk |
|---|---|---|---|
| (A) a free slot to start, none after | nothing new: a study is never in the worker count (today) | none | one or more planner runs above W while they run; each run is short and there are few next-stage studies and questions |
| (B) the slot is held until the planner run ends | a claimed next-stage study with no PR counts as in flight; for a `replan` line the coordinator assigns the issue while its planner runs and removes the assignee at the end (`docs/LOOP.md`) | two more coordinator steps per `replan` line; a lost assignee holds a slot until `stale` | a slot held by a planner run that ended without its unassign |

Recommendation: (A). It needs no new state, row 20 and `ROADMAP.md:56` stay true, and a planner run is short beside an implementer run. (B) is the literal "like its issues" and keeps the agents at W when tokens are the limit.

**Acceptance**
- [ ] PR #1278 is merged, and its row (5) and row 20 say (A) or (B) in words; then `gh issue close <this issue> --comment "Reading: A"` (or `B`)
