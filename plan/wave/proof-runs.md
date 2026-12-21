Title: tools/next says when the check of a running proof is due, and opens a passed proof again once a stage tag follows a change of its paths or its judge
Type: Task
Milestone: v0.3
Locks: process
Depends on: close-first

**Goal.** `tools/next` prints `due #N` when the check of a running proof may run and `rerun #N` when a passed proof no longer counts, each with the commands that act on it.

**Context.** `docs/EXIT.md#early-proofs`, with "Verdicts" (the owner, 2026-12-20). `DECISIONS.md`, "Staging runs start as early as the code allows": a `Run:` issue comments `Check after: <UTC time> run=<its folder>`, takes `needs-time` and ends; its check posts a comment whose first line is `Proof: <stage> row <N>: ok commit=<sha>` (`rows 2, 3, 4, 10` for several; ` judge=<sha>` for a kept verdict) and closes it. The `docs/LOOP.md` row that runs the commands of a line: #close-first.

**Design.** In `tools/next`:
- `due #N <- check after <time>: gh issue edit N --remove-label needs-time` for a `Run:` issue with `needs-time` whose newest trusted `Check after:` line is in the past;
- `rerun #N #M <- <path> since <sha>: gh issue reopen N --comment "Rerun: <path> since <sha>"`, and the same for each M, for a closed `Run:` issue whose newest trusted `Proof:` line names rows whose paths fail the check from its `commit` to `origin/dev`, or whose judge paths (the scripts of its rows, `tests/acceptance/lib.sh`, `oracle/`, `data/`) changed from its `judge`, when a tag `v*` is newer than that commit or the start stage is v1.0. The M are each closed `Run:` issue of lock `staging` that shares its record: the run it reads and every reader of that run.

The paths and the scripts of each row come from `docs/EXIT.md` at each call.

**Acceptance**
- [ ] `tools/next --self-test` passes with cases: `due` before and after its `Check after:` time; `rerun` for a change of a path of its row, none for a test folder only, none before a newer tag, at once in v1.0, none for an untrusted `Proof:` line
- [ ] `tools/next --self-test` passes with cases: a change of `lib.sh` or of the script of a row after its `judge` gives `rerun`, none for a `Proof:` line with no `judge`; a change of `v1.0-seeds.sh` gives `rerun` of the 7-day run (row 10) with its readers
- [ ] `tools/next --self-test` passes with a case: each `due` and `rerun` line ends in the exact commands above
- [ ] `tools/next` on `dev` prints no `rerun` line while no `Proof:` line exists
