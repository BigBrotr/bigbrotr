---
name: Close a milestone
about: The release 0.1.0 in its order, at the end of the harden phase; the run writes the report, the owner tags and closes.
---
<!-- As a file of plan/wave/: Title "Close <milestone>", Labels: needs-owner, Locks: plan, Depends on: * -->
**Goal.** <milestone> is tagged, its artefact runs, and the owner has read the report of the run.

Findings, ideas, the close pass, the sweeps and the soak passes of this milestone are comments
here (`Dogfood:`, `Simplify:`, `Tests:`, `CI:`, `Sweep <target>:`, `Soak:`, and one
`Record review: <mechanism>:` per mechanism, `docs/spec/code.md#review-rule`).
The PRs of the close say `Refs #<this issue>`. The run never tags.

**Acceptance**
- [ ] No other issue of this milestone is open. An issue that is not done
      moved to the next milestone, with a row in `DECISIONS.md`.
      Each `later` issue of the next milestone or with no milestone has a
      fate: a wave issue, stays, or closed with the reason.
- [ ] The close pass ran: each comment that `tools/next` asks for is here, and
      each finding has a fix, a box of an issue or a place in the plan. Tests
      that fail under load were fixed first; a move or refactor PR of the close
      shows the same test list and equal outputs before and after.
- [ ] The seed list and the CDN ranges are at most 60 days old, refreshed
      before the long runs that prove the release (`DECISIONS.md`, the seed list).
- [ ] The run's `Close report:` comment has: each row of the exit table in
      `docs/EXIT.md` with its script and its result on the real target
      (`tests/acceptance/run <milestone>`); the build and gate times of the
      `CI:` comment; the product and test lines per crate
      (`docs/spec/code.md#code-size`); what slipped and why; the open risks; the commit of
      `main` to tag (`tools/promote`), whose hosted run is green and whose
      artefact installs on a clean target; and the owner's exact commands.
- [ ] The owner read the report and
      `git diff --stat <the last commit that the owner read>..<that commit> -- tests/acceptance .claude tools .github`,
      then ran its commands: the tag `v0.1.0` on that commit, pushed; the release
      with its notes; the install from its documentation on a clean host; the
      milestone and this issue closed.
