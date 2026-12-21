Title: tools/next says when the check of a running proof is due, and the run keeps its stack until the check has ended
Type: Task
Milestone: v0.3
Locks: process
Depends on: close-first

**Goal.** `tools/next` prints `due #N` when the check of a running proof may run, and no other run takes the stack between the end of a run and the end of its check.

**Context.** `DECISIONS.md`, "Staging runs start as early as the code allows": a `Run:` issue comments its `Check after:` line (#run-line), takes `needs-time` and ends. A `due` line that removed the label freed the stack before the check: the READY run that more issues wait for started first (the 7-day run blocks 5 issues, the 72 h run 1), and its `deploy/staging/install` removed the `RUN_START` of the run to judge (the review of PR #1965). The holders: #staging-lock. The `docs/LOOP.md` word for `due`: #close-first.

**Design.** In `tools/next`: `due #N <- check after <time>` for a `Run:` issue with `needs-time`, not in flight, whose `Check after:` line is in the past. The line has no command: the label stays, and the coordinator starts the issue as a `start` item, so it is in flight with the label and holds `staging` (#staging-lock). The agent of the check ends the wait:
- a pass closes the issue with its `Proof:` line;
- a failure, or a run that was stopped, removes `needs-time`;
- a run that still goes on gets a newer `Check after:` line.

An agent that ends with none of the three leaves the label and the past time: `due` prints again.

**Acceptance**
- [ ] `tools/next --self-test` passes with cases: no `due` line before the `Check after:` time, one after it, none while the issue is in flight, one again after the assignee is removed, and one while a Close holds the starts (`held <- close M`)
- [ ] `tools/next --self-test` passes with a case: a due `Run:` issue keeps `needs-time` and holds `staging` against a READY `Run:` issue of lock `staging` that more issues wait for; that issue is not on the `start` line
- [ ] `tools/next --self-test` passes with cases: a `due` line for a `Run:` issue with no lock `staging` (a `tools/longrun` job); none for a line of an untrusted author; a `due` line is followed by no command line
