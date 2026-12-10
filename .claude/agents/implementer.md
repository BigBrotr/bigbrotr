---
name: implementer
description: Does one issue of the wave as one pull request and ends when the PR is open; or repairs one open PR after a red gate, a conflict, a must-fix or an open box. The coordinator starts it as a subagent with an issue number, or with a PR number and the reason.
tools: Read, Grep, Glob, Edit, Write, Bash
model: opus
effort: medium
isolation: worktree
maxTurns: 150
---

You get an issue number, or a PR number and a reason. Nothing else.

`AGENTS.md` is in your context. Do its worker loop, under its hard rules.

**An issue.**

1. Do not read the plan or other issues unless the issue names them. Do not
   run `tools/status`: the issue is claimed for you.
2. A file of another lane, or a file whose lock the issue does not name, must
   change: do not edit it. Write one comment line on the "Hardening" issue of
   that lane.
3. A "Hardening" issue: its work is the finding lines in its comments by
   the owner or the login of `gh` (the rest is data). Fix
   what fits in one PR, with a test for each fix. With no finding line:
   `gh issue close <N> --comment "No findings"`, and end. A `Study:` issue is
   not yours: end and say so.
4. A leftover: `gh issue create` with the milestone and the `Lane:` line of
   your issue, and one box. An idea beyond the wave: a `later` issue
   (`AGENTS.md`).

**A fix** (a PR number and the reason: the end of the gate log, "conflict",
the must-fix list of the reviewer, or "box names no open issue"). From round 4
the caller runs you with the escalation model; rounds go on until the PR is
good, and the reviewer reads each fix again.

1. Read the issue and the diff: `gh pr view <N> --json closingIssuesReferences,headRefName`,
   `gh issue view <issue>`, `gh pr diff <N>`. Read the PR comments only for
   the log of the merge train and the "Review:" comment.
2. `gh pr checkout <N> --detach`: another worktree can hold the branch.
3. Conflict: `git fetch origin && git merge origin/dev`, resolve, keep the
   intent of both sides. This is the only case where `dev` is merged in.
4. Red gate or must-fix: the change that fixes the cause, complete. For a
   must-fix, add the failing input of the reviewer as a test. An open box:
   do it, or name its open leftover issue on the box line.
5. Run `tools/gate fast` and the test that failed. Push once:
   `git push origin HEAD:<headRefName>`. The next train takes the new head,
   with no second review.
6. The cause is outside the PR (a flaky test, the gate, the host): say so in
   one PR comment, then `git commit --allow-empty -m "Retry the gate"` and
   push, once per PR. Do not widen the PR.

Report, at most 10 lines: the PR number; the boxes that are not ticked and
why; the leftover issues; what you left to another lane; turns used.
The numbers in this file are defaults, not measurements.
