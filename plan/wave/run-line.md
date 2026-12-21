Title: tools/next reads the Check after line of a run in one fixed form, and prints no soak line while a run has stopped the soak stack
Type: Task
Milestone: v0.3
Locks: process
Depends on: staging-lock

**Goal.** `tools/next` reads the time of the check of a run, its run folder and its Compose project from one comment line of a fixed form; a line of another form does nothing.

**Context.** `DECISIONS.md`, "Staging runs start as early as the code allows": the agent that starts a run comments the line, labels the issue `needs-time` and ends. `due` reads its time (#proof-due). `stop` puts its folder and its project into `rm` and `docker compose` commands that the coordinator runs (#close-stop), so no other text may pass. A run on a stack of its own has stopped the soak stack (`docs/EXIT.md`, "Runs"), which the soak sweeper reads.

**Design.** In `tools/next`:
1. The line: `Check after: <YYYY-MM-DDTHH:MMZ>`; then ` run=<folder>` for a staging run: `/work/staging/<name>`, `/work/staging-2/<name>` or `/work/staging-3/<name>`, the name of `a-z`, `0-9` and `-`; then ` project=<name>` for a stack of its own, of `a-z`, `0-9`, `_` and `-`.
2. The newest line of a trusted author that starts with `Check after:` decides. In another form it counts as none, and no older line takes its place.
3. An open `Run:` issue with `needs-time` and no line that counts is a `lint` line: nothing ends its wait.
4. No `soak` line while the line of a `Run:` issue that holds `staging` names a `project=` other than `bigbrotr-staging`.

**Acceptance**
- [ ] `tools/next --self-test` passes with cases: the line with a time only, with `run=`, and with `run=` and `project=` is read; a newer line of another form counts as none, also after an older line of the right form
- [ ] `tools/next --self-test` passes with cases: `run=/work/staging/x;id`, `run=/work/staging/../x`, `run=/work/scratch/x`, `project=a b`, a time that is no time and a line of an untrusted author count as none, and the issue is a `lint` line
- [ ] `tools/next --self-test` passes with cases: a holder with `project=bigbrotr-staging-2` gives no `soak` line; with `project=bigbrotr-staging` or no project the `soak` line is as before
- [ ] `tools/next` on `dev` prints the same lines as before this change while no `Run:` issue is open
