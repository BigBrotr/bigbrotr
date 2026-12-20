Title: tools/next keeps the one staging stack for one holder: a running proof, the readers of its record, or the close report of a stage with a staging row, which goes first
Type: Task
Milestone: v0.3
Locks: process, docs

**Goal.** One holder of the one staging stack at a time, and no stage close waits for a long proof (`docs/EXIT.md`, Fast rows).

**Context.** `DECISIONS.md`, "Staging runs start as early as the code allows": the lock `staging`, a name with no path on the `Locks:` line of each issue that takes the stack; only its holder runs `deploy/staging/install`; a close stops a run. Staging rows of a close: v0.2 row 4, v0.3 rows 1 and 11, v0.5 row 5, v0.9 rows 3 and 5.

**Design.** In `tools/next`:
1. A `Run:` issue with `needs-time` holds `staging` as a FLIGHT issue does; no other lock.
2. A closed `Run:` issue keeps `staging` while an open `Run:` issue of lock `staging` depends on it; only those take it.
3. A stage whose table in `docs/EXIT.md` has a row with "on staging" or "on the stack `bigbrotr-staging" that is no long proof (`#early-proofs`): while its Close issue is the only open issue of its milestone and has no `Close report:` comment, no `Run:` issue of lock `staging` starts (`held <- close M`). Its report line waits while an issue R holds `staging` and prints `stop #R <- close M` (`stop #R #M` with the closed readers of a closed R); then the report holds `staging` until its `Close report:` comment.

`docs/LOOP.md`: `stop` → a comment `Stopped: close M takes staging` on each, then `gh issue edit R --remove-label needs-time` (running) or `gh issue reopen` of each (closed).

**Acceptance**
- [ ] `tools/next --self-test` passes with cases: a `Run:` issue with `needs-time` holds `staging`, not `process`; a closed `Run:` issue passes `staging` to its open readers only, and frees it when they close
- [ ] `tools/next --self-test` passes with cases: a READY `Run:` issue of lock `staging` is held while the Close of a stage with a staging row is alone in its milestone, and starts after its `Close report:`
- [ ] `tools/next --self-test` passes with cases: a due report gives `stop` for a running `Run:` issue, and for a closed one with an open reader with its closed readers; a close whose only staging row is a long proof (v0.10) stops nothing
- [ ] `tools/next` on `dev` prints the same lines as before while no `Run:` issue is open
- [ ] `docs/LOOP.md` has the rule and the row `stop #R` within its word cap (`tools/profile --check`)
