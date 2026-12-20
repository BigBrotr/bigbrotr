Title: tools/next says when the check of a running proof is due, and opens a passed proof again once a stage tag follows a change of its paths or its judge
Type: Task
Milestone: v0.3
Locks: process, docs
Depends on: staging-lock

**Goal.** `tools/next` prints `due #N` when the check of a running proof may run and `rerun #N` when a passed proof no longer counts, and `docs/LOOP.md` says what to do with each line.

**Context.** `docs/EXIT.md#early-proofs` (the owner, 2026-12-20), with "Verdicts": a stale proof runs again once a stage tag is newer than its commit, at once in v1.0; readers of the 7-day record run again with a new run of row 2. `DECISIONS.md`, "Staging runs start as early as the code allows": a `Run:` issue comments `Check after: <UTC time>`, takes `needs-time` and ends; its check posts a comment whose first line is `Proof: <stage> row <N>: ok commit=<sha>` (`rows 2, 3, 4` for several; ` judge=<sha>` for a kept verdict) and closes it. The lock: #staging-lock.

**Design.** In `tools/next`: `due #N <- check after <time>` for a `Run:` issue with `needs-time` whose newest trusted `Check after:` line is in the past; `rerun #N <- <path> since <sha>` for a closed `Run:` issue whose newest trusted `Proof:` line names rows whose paths fail the check from its `commit` to `origin/dev`, or whose judge paths (the scripts of its rows, `tests/acceptance/lib.sh`, `oracle/`, `data/`) changed from its `judge`, when a tag `v*` is newer than that commit or the start stage is v1.0; the same line names each closed `Run:` issue of lock `staging` that shares its record: the run it reads and every reader of that run (`rerun #N #M`). The paths and scripts come from `docs/EXIT.md` at each call. In `docs/LOOP.md`: `due` → `gh issue edit N --remove-label needs-time`; `rerun` → `gh issue reopen` of each number with a comment `Rerun: <path> since <sha>`.

**Acceptance**
- [ ] `tools/next --self-test` passes with cases: `due` before and after its `Check after:` time; `rerun` for a change of a path of its row, none for a test folder only, none before a newer tag, at once in v1.0, none for an untrusted `Proof:` line
- [ ] `tools/next --self-test` passes with cases: a change of `lib.sh` or of the script of its row after its `judge` gives `rerun`, none for a `Proof:` line with no `judge`; a stale 7-day run gives `rerun` with its readers
- [ ] `tools/next` on `dev` prints no `rerun` line while no `Proof:` line exists
- [ ] `docs/LOOP.md` has the rows `due #N` and `rerun #N`, within its word cap (`tools/profile --check`)
