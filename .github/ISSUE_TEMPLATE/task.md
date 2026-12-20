---
name: Task
about: One work item, one mechanism. One PR does one issue or a bundle of up to 12 issues of one lane, of the start stage or the next.
---
<!-- Title: the outcome, not the activity. At most 400 words, one complete mechanism inside one
lane, no line limit. Acceptance: 3 to 6 boxes, each a command, a test name or a file; one is enough for an
owner step, a "Hardening", "Close" or "Study:" issue. Only a "Hardening" or a "Close" issue takes several PRs
(Refs #N). A study: title "Study: <question>", no Lane: line, Depends on: the issue or Close that gives it what it
measures (none for public data or the test corpus); Context names the options and the real data; Design names the
measurement and the depth of tools/profile; one box: "A comment of at most one page (options table, measured
numbers) and a draft PR "Plan decision: <question>" with the DECISIONS.md row". -->
Lane: <lane of ROADMAP.md>
Locks: <single-owner files this issue may change; delete the line if none>
Depends on: #<N>
Replaces: #<N: only in a Plan restructure, the open issue whose work this issue does: N stays open and the PR closes both (tools/next). In a plan file: the first line of the body. Delete the line if none>

**Goal.** <One sentence: what is true when this is done.>

**Context.** <Facts with file paths, or a reproduction. Link, do not copy.>

**Design.** <The chosen approach.> Out of scope: <what this issue does not do>.

**Open before claim** <Optional: the questions a plan PR must answer first; the issue carries the label `blocked` until then. Delete the heading if none.>

**Acceptance**
- [ ] <a command and its expected result>
- [ ] <a test name>
- [ ] <a file that must exist>
