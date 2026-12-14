Title: tools/next starts work one stage at a time: issues of the start stage only, a study or a replan only when an issue of that stage waits for it
Type: Task
Milestone: v0.1
Locks: process, docs

**Goal.** `tools/next` prints a start only by the order of starts (`DECISIONS.md`, "Plan ahead, start one stage at a time") and `docs/LOOP.md` says the same, so a restarted coordinator keeps the rule.

**Context.** `plan()` makes an issue READY in any milestone; `actions()` prints a `study` line for each READY study and a `replan` line for the bottleneck of the wave; `docs/LOOP.md`, step 6, says "READY issues of any stage" (1,275 of 1,300 words). Neither file is a core file.

**Design.** The row defines "can move", the start stage and the place. In `tools/next`: a row that would be READY with a place after the start stage is `held  <- stage <start stage>` and fills no lane queue. RED and `correctness` rows do not change. A `study` line needs a place up to the start stage, or a comment by a trusted login on the study (a queued measurement). The `replan` bottleneck is taken among the issues with such a place. The `replan PR` line and the lines of the Close issue do not change. Out of scope: `tools/profile`; a PR at step `owner` of an issue with no label `needs-owner` (it holds its stage); the `plan` line of `tools/status`.

**Acceptance**
- [ ] `tools/next --self-test`, case "one stage at a time": with a v0.1 issue in flight, a v0.2 issue with closed dependencies is `held  <- stage v0.1`, not on the `start` line; a RED row and a v0.2 `correctness` issue are on it
- [ ] Same case: when each open v0.1 issue has the label `needs-owner`, or `blocked` with closed dependencies, or waits only for such issues, the v0.2 issue is on the `start` line; with `blocked` removed from one, it is `held` again
- [ ] Same case: a READY study that only a v1.0 issue waits for has no `study` line; it has one when a v0.1 issue waits for it, or with a trusted comment; a v0.3 issue that a v0.1 issue waits for is READY
- [ ] Same case: no `replan  bottleneck` line names a v0.3 issue that no issue up to the start stage waits for
- [ ] `docs/LOOP.md`, steps 6 and 7, and the docstring of `tools/next` name the start stage; `tools/profile --check --offline` exits 0
- [ ] The PR body has `tools/next` on `dev` before and after: the rows now `held  <- stage`, the `start` line
