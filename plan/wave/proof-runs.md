Title: tools/next keeps the staging lock of a running proof, says when its check is due, and opens a passed proof again once a stage tag follows a change of its paths
Type: Task
Milestone: v0.3
Locks: process, docs

**Goal.** A `Run:` issue whose run goes on keeps its locks, `tools/next` prints `due #N` when its check may run and `rerun #N` when a passed proof no longer counts, and `docs/LOOP.md` says what to do with each line.

**Context.** `docs/EXIT.md#early-proofs` (the owner, 2026-12-20): a proof of commit C counts for T by the check there, with the paths of its row (the sets expanded); a stale proof runs again once a stage tag is newer than C, and at once in v1.0. `DECISIONS.md`, "Staging runs start as early as the code allows": a `Run:` issue starts its run, comments `Check after: <UTC time>`, takes `needs-time` and ends; its check posts `Proof: <stage> row <N>: ok commit=<sha>` (`rows 2, 3, 4` for several) as the first line of a comment and closes it; the lock `staging` is the one stack. Today `tools/next` frees the locks of an issue that is not FLIGHT and reads no `Check after:` or `Proof:` line.

**Design.** In `tools/next`: a `Run:` issue with the label `needs-time` holds its locks as a FLIGHT issue does; `due #N <- check after <time>` for such an issue whose newest `Check after:` line by a trusted login is in the past; `rerun #N <- <path> since <sha>` for a closed `Run:` issue whose newest trusted `Proof:` line names rows whose paths fail the check of `docs/EXIT.md#early-proofs` from its commit to `origin/dev`, when a tag `v*` is newer than that commit or the start stage is v1.0. The paths come from `docs/EXIT.md` at each call, never a copy. In `docs/LOOP.md`: `due` → `gh issue edit N --remove-label needs-time`; `rerun` → `gh issue reopen N` with a comment `Rerun: <path> since <sha>`. Out of scope: the held-out scripts (#owner-proof-paths); the runs.

**Acceptance**
- [ ] `tools/next --self-test` passes with cases: a `Run:` issue with `needs-time` holds its lock against a READY issue of the same lock; `due` before and after its `Check after:` time; `rerun` for a change of a path of its row, none for a change of a test folder only, none across the fold commit alone, none before a newer tag, at once in v1.0, none for an untrusted `Proof:` line
- [ ] `tools/next` on `dev` prints no `rerun` line while no `Proof:` line exists
- [ ] `docs/LOOP.md` has the rows `due #N` and `rerun #N`, within its word cap (`tools/profile --check`)
