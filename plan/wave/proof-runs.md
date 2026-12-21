Title: tools/next opens a passed proof again once a stage tag follows a change of its paths or its judge
Type: Task
Milestone: v0.3
Locks: process
Depends on: proof-due, close-stop

**Goal.** `tools/next` prints `rerun #N` when a passed proof no longer counts, with the commands that open it again.

**Context.** `docs/EXIT.md#early-proofs`, with "Verdicts". `DECISIONS.md`, "Staging runs start as early as the code allows": the check of a run posts a comment whose first line is `Proof: <stage> row <N>: ok commit=<sha>` (`rows 2, 3, 4, 10` for several; ` judge=<sha>` for a kept verdict) and closes the issue. One `git diff` over the sets of a row hid `crates/replay/` from load (the review of PR #1965). The `docs/LOOP.md` row: #close-first.

**Design.** In `tools/next`: `rerun #N #M <- <path> since <sha>` and under it one line per issue, `gh issue reopen N --comment "Rerun: <path> since <sha>"`, for a closed `Run:` issue whose newest trusted `Proof:` line names rows whose paths fail the check from its `commit` to `origin/dev`, or whose judge paths (the scripts of its rows, `tests/acceptance/lib.sh`, `oracle/`, `data/`) changed from its `judge`, when a tag `v*` is newer than that commit or the start stage is v1.0. The M are each closed `Run:` issue of lock `staging` that shares its record: the run it reads and every reader of that run. Row 8 (an `Owner:` issue) is judged at the v1.0 close.

The check runs one `git diff` for each set and each single path of a row, as `proof_same` does (#owner-proof-paths). The paths and the scripts of each row come from `docs/EXIT.md` at each call.

**Acceptance**
- [ ] `tools/next --self-test` passes with cases: `rerun` for a change of a path of its row, none for a test folder only, none before a newer tag, at once in v1.0, none for an untrusted `Proof:` line
- [ ] `tools/next --self-test` passes with a case, in a repository of the test whose commit changes only `crates/replay/src/` (as `1ecb9686` on `dev`): `rerun` for a `Proof:` line of v1.0 row 5 or row 18, none for row 1
- [ ] `tools/next --self-test` passes with cases: a change of `lib.sh` or of the script of a row after its `judge` gives `rerun`, none for a `Proof:` line with no `judge`; a change of `v1.0-seeds.sh` gives `rerun` of the 7-day run (row 10) with its readers
- [ ] `tools/next --self-test` passes with a case: each `rerun` line is followed by its exact command lines
- [ ] `tools/next` on `dev` prints no `rerun` line while no `Proof:` line exists
