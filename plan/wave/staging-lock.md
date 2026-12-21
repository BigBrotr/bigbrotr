Title: tools/next keeps the one staging stack for one holder: a running proof or the readers of its record
Type: Task
Milestone: v0.3
Locks: process

**Goal.** One holder of the one staging stack at a time: a `Run:` issue holds the lock `staging` from the start of its run to the end of its check, and the record of a finished run stays for the `Run:` issues that read it (`DECISIONS.md`, "Staging runs start as early as the code allows").

**Context.** The lock `staging` is a name with no path on the `Locks:` line of each issue that takes the stack, so no row of the table of locks; only its holder runs `deploy/staging/install`. During the build one staging stack is up at a time (`docs/EXIT.md`, "Runs"). v1.0 rows 4, 9, 15 and 18 read the record of the 7-day run (#run-7d), and row 10 its days. Today a `Run:` issue with `needs-time` holds no lock, so a READY `Run:` issue of lock `staging` starts on a stack that a run still uses. A hold that ends when the check is due is not enough: the READY issue that more issues wait for starts first, and its install removes the `RUN_START` of the run to judge (the review of PR #1965). The line of a run: #run-line. The close that goes first: #close-first. The `due` line: #proof-due.

**Design.** In `tools/next`:
1. A `Run:` issue with `needs-time` holds `staging` as a FLIGHT issue holds its locks, also while it is in flight with the label: the label stays until its check ends (#proof-due). It holds no other lock (the scale run waits 12 h in the queue of `tools/longrun` and holds no lock `process` for that time).
2. A closed `Run:` issue keeps `staging` while an open `Run:` issue of lock `staging` depends on it; only those take it, and it is free when they close.

**Acceptance**
- [ ] `tools/next --self-test` passes with cases: a `Run:` issue with `needs-time` holds `staging` against a READY `Run:` issue of lock `staging` that more issues wait for, also in flight with the label; it holds no lock `process`
- [ ] `tools/next --self-test` passes with cases: a closed `Run:` issue passes `staging` to its open readers and to no other issue, and frees it when they close
- [ ] `tools/next` on `dev` prints the same lines as before this change while no `Run:` issue is open
