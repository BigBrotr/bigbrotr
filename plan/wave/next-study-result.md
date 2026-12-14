Title: tools/next prints the study line of a study with a result in any stage
Type: Task
Milestone: v0.1
Locks: process
Depends on: next-one-stage

**Goal.** A study whose measurement has its result gets its second planner run at once, in any stage, so what is in flight finishes (`DECISIONS.md`, "Plan ahead, start one stage at a time", (1), and the row of the studies).

**Context.** After #next-one-stage a READY study has its `study` line only when its place is the start stage. A queued study has the label `needs-time` and no assignee; at the result line of its job `tools/longrun` removes the label and writes a comment that starts with `Measurement done (tools/longrun)`. The study is then READY, and nothing but that comment tells it from a study that has not started. Today #526, #957 and #1190 are queued and are issues of v1.0, so each would wait for v1.0 with its result.

**Design.** In `tools/next`: a READY study that the stage holds has its `study` line when a comment by a trusted login starts with `Measurement done`. The comments are read only for such a study, one `gh` call each. A coordinator note does not start with these words, so it starts no study. Out of scope: the end of a wait that no tool reads (#later-wait-ends); the milestone of a study.

**Acceptance**
- [ ] `tools/next --self-test`, case "a study with a result": with the start stage v0.1, a READY study of v1.0 has no `study` line; with a comment by a trusted login that starts with `Measurement done` it has one
- [ ] Same case: a comment by another login, or one by a trusted login with other first words, gives no `study` line
- [ ] Same case: the comments are fetched for no row but a READY study with a place after the start stage (the test counts the calls)
