Title: tools/next lets the close report of a stage with a staging row take the stack first, and prints the commands that stop the run on it
Type: Task
Milestone: v0.3
Locks: process, docs
Depends on: staging-lock

**Goal.** No stage close waits for a long proof: the close report of a stage with a fast row on staging takes the stack, and the run it stops writes nothing more and leaves no stack up.

**Context.** `DECISIONS.md`, "Staging runs start as early as the code allows". Fast rows on staging: v0.2 row 4, v0.3 rows 1 and 11, v0.5 row 5, v0.9 rows 3 and 5. A `Run:` issue comments `Check after: <UTC time> run=<its folder>`; its `start` loop ends once that `RUN_START` is gone (#owner-proof-verdict). Each staging folder `/work/<name>` is the Compose project `bigbrotr-<name>` (`docs/EXIT.md`, "Runs"). `docs/LOOP.md` has 6 words free (`tools/profile`).

**Design.** In `tools/next`, for a stage whose table in `docs/EXIT.md` has a row with "on staging" or "on the stack `bigbrotr-staging" that is no long proof (`#early-proofs`):
1. While its Close issue is the only open issue of its milestone and has no `Close report:` comment, no `Run:` issue of lock `staging` starts (`held <- close M`).
2. Its report line waits while an issue in flight holds `staging`. For a holder R with `needs-time` it prints `stop #R <- close M: rm <run>/RUN_START`, with `docker compose -p bigbrotr-<name> down` when `<run>` is not under `/work/staging/`, and `gh issue edit R --remove-label needs-time`; for a closed holder, `gh issue reopen` of R and of its closed readers. `<run>` comes from the newest trusted `Check after:` line of R.
3. Then the report holds `staging` until its `Close report:` comment.

In `docs/LOOP.md` one row: `| stop, due, rerun | Run the commands after the colon, in order |`; the PR cuts as many words elsewhere, names each cut, and drops no rule.

**Acceptance**
- [ ] `tools/next --self-test` passes with cases: a READY `Run:` issue of lock `staging` is held while the Close of a stage with a staging row is alone in its milestone, and starts after its `Close report:`
- [ ] `tools/next --self-test` passes with cases: a due report and a `needs-time` holder with `run=/work/staging/run72h` print `rm /work/staging/run72h/RUN_START` and no `down`; with `run=/work/staging-2/run-smallmem`, also `docker compose -p bigbrotr-staging-2 down`; a closed holder prints the reopen of it and its closed readers; a holder in flight: the report waits
- [ ] `tools/next --self-test` passes with a case: a close whose only staging row is a long proof (v0.10) holds and stops nothing
- [ ] `docs/LOOP.md` has the row, and `tools/profile --check` passes
