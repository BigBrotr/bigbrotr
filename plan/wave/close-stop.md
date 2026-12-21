Title: tools/next prints the commands that stop the run on the staging stack for a close report
Type: Task
Milestone: v0.3
Locks: process
Depends on: close-first

**Goal.** The run that a close report stops writes nothing more and leaves no stack up but the soak stack: the `stop` line of `tools/next` has every command for it.

**Context.** `DECISIONS.md`, "Staging runs start as early as the code allows". The report of a stage with a staging row goes first (#close-first). The `Check after:` line of a run names its folder and, for a stack of its own, its Compose project (#run-line); its `start` loop ends once that `RUN_START` is gone (#owner-proof-verdict). A run on a stack of its own has stopped the soak stack (`docs/EXIT.md`, "Runs"). The rule "`/work/<name>` is project `bigbrotr-<name>`" missed the stacks under `/work/staging/` (the review of PR #1965).

**Design.** When the report line of #close-first no longer waits and a holder is left, `tools/next` prints `stop #R <- close M` and under it one command per line, in this order:
1. For a holder R with `needs-time`, from its `Check after:` line: with a `run=`, `rm -f <run>/RUN_START`; with a `project=` other than `bigbrotr-staging`, `docker compose -p <project> down`; then `gh issue edit R --remove-label needs-time`. With no line that counts: no command, and the report waits (the `lint` line names the issue).
2. When the stack holds the record of a closed `Run:` issue (rule 2 of #staging-lock): `gh issue reopen` of that issue and of its closed readers.
3. With such a `project=`, last: `docker compose -p bigbrotr-staging start`. It fails when the soak stack has no container; then the rows of the report install it.

Each command gives the same end when it runs twice.

**Acceptance**
- [ ] `tools/next --self-test` passes with cases, for a report that no longer waits and a `needs-time` holder: `run=/work/staging/run72h` gives `rm -f /work/staging/run72h/RUN_START` and the label command, and no `docker` line; `run=/work/staging-2/run-smallmem project=bigbrotr-staging-2` gives also `docker compose -p bigbrotr-staging-2 down` and, last, `docker compose -p bigbrotr-staging start`
- [ ] `tools/next --self-test` passes with a case: a reader with `run=/work/staging/run-import project=bigbrotr-import` prints its `rm -f`, its `down`, the label command, the reopen of the closed run it reads and of its closed readers, then the `start`
- [ ] `tools/next --self-test` passes with cases: a closed holder with no run prints only the reopens; a holder with `needs-time` and no line that counts prints no command; a line with a time only prints only the label command
