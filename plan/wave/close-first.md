Title: tools/next lets the close report of a stage with a staging row take the stack first
Type: Task
Milestone: v0.3
Locks: process, docs
Depends on: run-line

**Goal.** No stage close waits for a long proof: the close report of a stage with a fast row on staging takes the stack before any run that waits, after a check that is due.

**Context.** `DECISIONS.md`, "Staging runs start as early as the code allows". Fast rows on staging: v0.2 row 4, v0.3 rows 1 and 11, v0.5 row 5, v0.9 rows 3 and 5. A report that waited for the stack held the v0.3 tag up to 72 h. The holders of `staging`: #staging-lock. The commands that stop a run: #close-stop. The `due` line: #proof-due. `docs/LOOP.md` has 6 words free (`tools/profile`).

**Design.** In `tools/next`, for a stage whose table in `docs/EXIT.md` has a row with "on staging" or "on the stack `bigbrotr-staging" that is no long proof (`#early-proofs`):
1. While its Close issue is the only open issue of its milestone and has no `Close report:` comment, no `Run:` issue of lock `staging` starts (`held <- close M`).
2. A check that is due goes first: the report line waits while the `Check after:` time of a holder with `needs-time` is past (#run-line), as for an issue in flight that holds `staging`. A finished run is judged, not stopped.
3. Then the report line stops the other holders (#close-stop) and holds `staging` until its `Close report:` comment.

In `docs/LOOP.md`, for the lines of #close-stop, #proof-due and #proof-runs: the row `| stop, rerun | Run each command line under it, alone, in order |`, and the word `due` in the row of `start` (a `due` item starts as a `start` item does); the PR cuts as many words elsewhere, names each cut, and drops no rule.

**Acceptance**
- [ ] `tools/next --self-test` passes with cases: a READY `Run:` issue of lock `staging` is held while the Close of a stage with a staging row is alone in its milestone, and starts after its `Close report:`
- [ ] `tools/next --self-test` passes with cases: with a holder in flight, and with a `needs-time` holder whose `Check after:` time is past, the report line waits; with a holder whose time is not past it does not
- [ ] `tools/next --self-test` passes with a case: a close whose only staging row is a long proof (v0.10) holds and stops nothing
- [ ] `docs/LOOP.md` has the row and `due` in the row of `start`, and `tools/profile --check` passes
