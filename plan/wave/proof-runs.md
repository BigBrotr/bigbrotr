Title: tools/next says when the check of a running proof is due, and opens a passed proof again once a stage tag follows a change of its paths
Type: Task
Milestone: v0.3
Locks: process, docs
Depends on: staging-lock

**Goal.** `tools/next` prints `due #N` when the check of a running proof may run and `rerun #N` when a passed proof no longer counts, and `docs/LOOP.md` says what to do with each line.

**Context.** `docs/EXIT.md#early-proofs` (the owner, 2026-12-20): a proof of commit C counts for T by the check there, with the paths of its row (the sets expanded; only test folders left out); a stale proof runs again once a stage tag is newer than C, and at once in v1.0. Readers of the 7-day record run again only after a new run of row 2. `DECISIONS.md`, "Staging runs start as early as the code allows": a `Run:` issue comments `Check after: <UTC time>`, takes `needs-time` and ends; its check posts a comment whose first line is `Proof: <stage> row <N>: ok commit=<sha>` (`rows 2, 3, 4` for several) and closes it. The lock: #staging-lock.

**Design.** In `tools/next`: `due #N <- check after <time>` for a `Run:` issue with `needs-time` whose newest `Check after:` line by a trusted login is in the past; `rerun #N <- <path> since <sha>` for a closed `Run:` issue whose newest trusted `Proof:` line names rows whose paths fail the check from its commit to `origin/dev`, when a tag `v*` is newer than that commit or the start stage is v1.0; the same line names the closed `Run:` issues of lock `staging` that it depends on (`rerun #N #M`: a reader of a record runs again with the run that makes it). The paths come from `docs/EXIT.md` at each call, never a copy. In `docs/LOOP.md`: `due` → `gh issue edit N --remove-label needs-time`; `rerun` → `gh issue reopen` of each number with a comment `Rerun: <path> since <sha>`. Out of scope: the held-out scripts (#owner-proof-paths); the runs.

**Acceptance**
- [ ] `tools/next --self-test` passes with cases: `due` before and after its `Check after:` time; `rerun` for a change of a path of its row, none for a change of a test folder only, none before a newer tag, at once in v1.0, none for an untrusted `Proof:` line
- [ ] `tools/next --self-test` passes with a case: a stale reader of the 7-day record gives `rerun` with the 7-day run's issue
- [ ] `tools/next` on `dev` prints no `rerun` line while no `Proof:` line exists
- [ ] `docs/LOOP.md` has the rows `due #N` and `rerun #N`, within its word cap (`tools/profile --check`)
