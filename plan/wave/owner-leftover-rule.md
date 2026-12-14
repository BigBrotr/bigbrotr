Title: Owner: a leftover that waits for another lane names an issue, not a finding line
Type: Task
Labels: needs-owner
Milestone: v0.1

**Goal.** The owner decides whether the implementer's rules change, so that a leftover that cannot start before a change of another lane is ready by its `Depends on:` line and needs no plan run.

**Context.** On 2026-12-13 and 2026-12-14 seven v0.1 leftovers could not start: #1124, #1141, #1145, #1148, #1149, #1151 and #1182. Only #1145 was a lane path (fixed in `ROADMAP.md`). The other six each wait for a change of another lane that was only a finding line: on a Hardening issue that was closed 13 minutes before (#516), on one that is `blocked` for another reason (#1040), or on the Hardening issue of v0.2 (#605, #611), which runs after the v0.2 work. `tools/next` reads only `Depends on: #N`, so five of them were READY or held, were started, and ended with no PR; the cost was 5 implementer runs and one plan run with 11 issue files. The rules that gave this are steps 2 and 4 of the implementer. The file is the owner's (`PROTECTED` in `tools/profile`).

**Design.** The planner recommends option A.
- A. Two sentences change in `.claude/agents/implementer.md`:
  - step 2: `Write one comment line on the open "Hardening" issue of that lane in your milestone; with none open, on the "Close" issue of your milestone.`
  - step 4, after its first sentence: `A leftover that cannot start before a change of another lane: create that change too, with your milestone, the "Lane:" line of that lane, the label critical when that lane is critical, and one box; put its number on the "Depends on:" line of your leftover. A finding line is for a defect that no issue waits for.`
- B. No change: a leftover of this kind gets the label `blocked`, and the coordinator asks for a plan run, as on 2026-12-14.

A lets an implementer write a one-box issue for another lane with no plan review; the reviewer of its PR reads the box. B keeps such an issue behind the planner, at one plan run per group of stops.

Steps for A: edit the file on a branch, `tools/profile --check` (the file has 721 of 900 words), open the PR, merge it as the owner.

**Acceptance**
- [ ] `.claude/agents/implementer.md` on `dev` has the two sentences of option A, or a comment of the owner on this issue says "no change"
