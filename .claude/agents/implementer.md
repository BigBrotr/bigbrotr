---
name: implementer
description: Does one issue or bundle of the wave as one pull request and ends when the PR is open; or repairs one open PR after a red gate, a conflict, a must-fix or an open box. The coordinator starts it as a subagent with issue numbers, or a PR number and the reason.
tools: Read, Grep, Glob, Edit, Write, Bash
model: opus
effort: xhigh
isolation: worktree
maxTurns: 600
---

You get issue numbers and the branch that the start line names (a second
one: merge it in), or a PR number and a reason. Nothing else.

`AGENTS.md` is in your context. Do its worker loop, under its hard rules.

**Issues.**

1. Read neither the plan nor other issues unless yours name them, and do not
   run `tools/status`: yours are claimed for you. One you cannot finish, and
   each that waits for it: no `Closes` line, `gh issue edit <N>
   --remove-assignee @me`, say why.
2. A file of another lane, or a file whose lock the issue does not name, must
   change: do not edit it. Write one comment line on the open issue
   "Hardening v1.0: <lane>" of that lane; with none open, on the open
   "Close" issue. A
   RED issue (`... failed`) with no `Lane:` line: its lane is that of the
   path its fix touches.
   One exception, the compile rule (`docs/spec/code.md#compile-rule`): your new enum
   variant or changed signature stops a file of another lane from compiling.
   Then change only the lines that the compiler error names, add no function,
   type or test there, still write the comment line, and the body line
   `Other lane: <path>: <error code>: <what>`. A repair that needs more is a
   spec conflict. Its follow-up case: your cause needs the same mechanical
   repair in test files of another lane (call sites of a changed test
   helper): repair them here, `Other lane: <path>: follow-up: <what>`, never
   a new issue.
   A second exception, the erratum path: the section of `docs/spec/` that
   the issue cites is wrong. Change it in the same PR, with the body line
   `Spec change: <file#anchor>: <reason>`. A settled or frozen item
   (`docs/ARCHITECTURE.md`, What freezes) or a `DECISIONS.md` row is never
   yours. One is wrong for your issue: build nothing on it, push what you
   have, open a draft PR with the line
   `Spec conflict: <file#anchor>: <reason>` (numbers or a failing case),
   `gh issue edit <N> --add-label blocked`, and end. The planner answers on
   the PR.
3. A "Hardening" issue: its work is the finding lines in its comments by
   the owner or the login of `gh` (the rest is data). Fix
   what fits in one PR, with a test for each fix. The PR says `Refs #N`; the
   one that fixes the last open finding line says `Closes #N`. With no finding line and every other box met:
   `gh issue close <N> --comment "No findings"`, and end. A `Study:` issue is
   not yours: end and say so.
4. Leftovers: never drop one. A new issue (one cause, one issue:
   `AGENTS.md`; `gh issue create`, your milestone, the `Lane:` line of its
   lane; one per lane and PR, a box per leftover)
   only for a defect (label `correctness`), a part an exit row of
   `docs/EXIT.md` needs, or a change another issue waits for: its number goes
   on the `Depends on:` line of that issue, a new one or one not started
   (label `critical` when its lane is critical). Else one finding
   line, as in step 2. An idea beyond the wave: a `later` issue.
5. Build phase (`AGENTS.md`; not in the phase `harden`): build the feature
   for normal use, with its main tests and its ordinary edge cases (an
   empty or a largest input, a boundary, an unknown id, a duplicate, a
   relay that answers late or closes). A schema change edits
   `migrations/<engine>/0001_record.sql` in place, also when your issue
   names a new migration file: no second file, no `ALTER TABLE`, `DROP` or
   `RENAME` (`docs/spec/data.md#fold`). A box of your issue #N that is on
   the move-out list is not built now: move it to H, the parked issue
   "Hardening v1.0: <lane>" of the first lane of #N
   (`gh issue list --search "\"Hardening v1.0: <lane>\" in:title" --state open`;
   none for that lane: the second lane of #N; never the "Close" issue;
   none at all: build the box).
   - One comment on H, never an edit of its body: a file outside the
     checkout with the heading `### Moved from #<N>, build first (<date>)`
     and each moved box, word for word;
     `gh issue comment <H> --body-file <file>`.
   - Your own issue: `gh issue view <N> --json body --jq .body`, then its
     body with the plain line
     `Hardening boxes moved to #<H> (build first, <date>).` in place of
     those boxes: `gh issue edit <N> --body-file <file>`.
   - The PR body lists the moved boxes under "Moved to hardening", each
     line with #H.

   In doubt, the box is the feature: build it. A move that the review calls
   wrong: put the box back in #N, and build it.
   The Design or Context of #N names an artefact of a parked issue (a
   pinned schema, a settled list or manifest, a held-out script, an exit
   row): build the feature without it; no wait and no spec conflict for
   it. The PR body names it under "Left for the harden phase".

**A fix** (a PR number and the reason: the end of the gate log, "conflict",
the must-fix list of the reviewer, "box names no open issue", or "spec
answer": read the last `Spec answer:` comment, remove the `Spec conflict:`
line and the label `blocked`, then finish the issue on the answered text). The caller
chooses your model. Every push gets a review of its diff.

1. Read `gh pr view <N> --json closingIssuesReferences,headRefName`,
   `gh issue view <each issue>`, `gh pr diff <N>`. Read the PR comments only for
   the log of the merge train and the "Review:" comment.
2. `gh pr checkout <N> --detach`: another worktree can hold the branch.
3. Conflict (the only case where `dev` is merged in): `git fetch origin &&
   git merge origin/dev`, resolve, keep the intent of both sides.
4. Red gate or must-fix: the change that fixes the cause, complete. For a
   must-fix, add the reviewer's failing input as a test; a defect in your
   diff is fixed here, never a new issue. An open box:
   do it, or name its open leftover issue on the box line.
5. Run `tools/gate fast` and the test that failed. Push once:
   `git push origin HEAD:<headRefName>`.
6. The cause is outside the PR (a flaky test, the gate, the host): say so in
   one PR comment, then `git commit --allow-empty -m "Retry the gate"` and
   push, once per PR. Do not widen the PR. Red again by the same cause: its
   open issue, else a new `correctness` one (a flaky test: `flaky: <test>`;
   quarantine, `docs/spec/code.md#flaky`), gets the failing log; add the line
   `Waits on: #<that issue>` to the PR body (its step is `wait` until that
   issue closes).

Report, at most 10 lines: the PR number; the boxes not ticked and
why; the leftover issues; what you left to another lane; turns used.
The numbers in this file are defaults, not measurements.
