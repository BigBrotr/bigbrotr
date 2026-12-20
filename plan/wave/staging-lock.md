Title: tools/next keeps the one staging stack for one holder: a running proof, the readers of its record, or the close report of a stage with a staging row
Type: Task
Milestone: v0.3
Locks: process, docs

**Goal.** No two users of the one staging stack overlap: a `Run:` issue whose run goes on keeps its locks, the record of a finished run stays for the `Run:` issues that read it, and the report of a close whose exit table runs on staging waits for the stack and holds it.

**Context.** `DECISIONS.md`, "Staging runs start as early as the code allows": during the build the one stack (cores 24-27) takes the runs in turn; the lock `staging` is a name with no path on the `Locks:` line of each issue that takes the stack, and only its holder runs `deploy/staging/install`. `docs/EXIT.md#early-proofs`, "Verdicts": rows 4, 9, 10, 15 and 18 read the record of the 7-day run (#run-7d), so it stays until #run-restore, #run-audit and #run-import end. The close reports of v0.2 (row 4), v0.3 (rows 1 and 11), v0.5 (row 5) and v0.9 (rows 3 and 5: `bigbrotr-staging-2`, on the same cores) run on staging. Today a `close` line holds no lock.

**Design.** In `tools/next`: (1) a `Run:` issue with the label `needs-time` holds its locks as a FLIGHT issue does; (2) a closed `Run:` issue with the lock `staging` keeps that lock while an open `Run:` issue that depends on it and takes `staging` is open, and only those take it; (3) a stage whose table in `docs/EXIT.md` has a row that says "on staging" or "on the stack `bigbrotr-staging": its line `close M #N <- report` waits while another issue holds `staging` (`<- report, staging #R`), and from that line to its `Close report:` comment it holds `staging`. `docs/LOOP.md` names the rule in the `close` row. Out of scope: the `due` and `rerun` lines (#proof-runs); the held-out scripts.

**Acceptance**
- [ ] `tools/next --self-test` passes with cases: a `Run:` issue with `needs-time` holds `staging` against a READY `Run:` issue; a closed `Run:` issue passes `staging` to its open readers and to no other issue, and frees it when they close
- [ ] `tools/next --self-test` passes with cases: the report line of a close with a staging row waits for a `Run:` issue that holds `staging`, then holds it until its `Close report:` comment; a close with no staging row holds nothing
- [ ] `tools/next` on `dev` prints the same lines as before this change while no `Run:` issue is open
- [ ] `docs/LOOP.md` says the rule within its word cap (`tools/profile --check`)
