---
name: Close a milestone
about: The checklist that closes a milestone. One per milestone; the owner closes it.
---
<!-- As a file of plan/wave/: Title "Close <milestone>", Labels: needs-owner, Locks: plan, Depends on: *
     Before the first tag, <previous tag> is the first commit: git rev-list --max-parents=0 HEAD -->
**Goal.** <milestone> is tagged, its artefact runs, and the owner has run it.

Findings, ideas, the close pass and the sweeps of this milestone are comments
here (`Dogfood:`, `Simplify:`, `Tests:`, `CI:`, `Sweep <target>:`).
The PRs of the close say `Refs #<this issue>`; the owner closes the issue.

**Acceptance**
- [ ] `tools/next` shows only this issue and pull-ahead issues. An issue that
      is not done moved to the next milestone, with a row in `DECISIONS.md`.
      Each `later` issue of the next milestone or with no milestone has a
      fate: a wave issue, stays, or closed with the reason.
- [ ] The close pass ran: each comment that `tools/next` asks for is here, and
      each finding has a fix, a box of an issue or a place in the plan. Tests
      that fail under load were fixed first; a move or refactor PR of the close
      shows the same test list and equal outputs before and after.
- [ ] One comment here has: each exit criterion of `ROADMAP.md` with its
      command and its result on the real target; what slipped and why; the
      open risks.
- [ ] The owner ran the product for its purpose on the real target, and read
      `git diff --stat <previous tag>..origin/main -- tests/acceptance .claude tools .github`:
      the owner knows every change.
- [ ] `main` holds the last merge of the milestone (`tools/promote`). The tag
      is on that commit; the artefact of its hosted run installs on a clean
      target. The milestone is closed, and the next wave is published.
