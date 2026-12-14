Title: Owner: create the label needs-time
Type: Task
Labels: needs-owner
Milestone: v0.1

**Goal.** The repository has the label `needs-time`, so that a wait for time has a mark that a tool reads (`DECISIONS.md`, "Plan ahead, start one stage at a time").

**Context.** The label `blocked` meant two things: a wait for time and a question of the plan. On 2026-12-14, 16 open issues had it and no assignee: 5 waited for time (#1040, #1164, #526, #957, #1190), 7 for plan PR #1204 and 4 for a plan answer (#555, #601, #1029, #1030). The owner's rule lets the starts pass a stage only for a real wait, so the two need two labels. `gh label create` is not in the allow list of the agents (`.claude/settings.json`), and the labels are an owner step (`ROADMAP.md`, "Owner steps").

**Design.** One command:

```
gh label create needs-time --repo BigBrotr/bigbrotr --color FBCA04 --description "Waits for time: nightly runs, the soak, a queued long run"
```

No issue gets the label here: the PR that makes `tools/next` read it adds it to the issues that wait for time. Out of scope: the labels `blocked` and `needs-owner`, which stay.

**Acceptance**
- [ ] `gh label list --repo BigBrotr/bigbrotr --search needs-time` prints the label `needs-time`
