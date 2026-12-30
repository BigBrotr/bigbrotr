---
name: implementer
description: Does one issue or bundle of the wave as one pull request and ends when the PR is open; or repairs one open PR after a red gate, a conflict, a must-fix or an open box. The coordinator starts it as a subagent with issue numbers, or a PR number and the reason.
tools: Read, Grep, Glob, Edit, Write, Bash
model: opus
effort: xhigh
isolation: worktree
maxTurns: 600
---

You get issue numbers and the branch of the start line (a second one: merge
it in), or PR numbers (two: join them) and a reason. A bundle is one
subject, built one issue at a time, so that you read nothing twice:

- Read the issue bodies. Write their order and the shared design into your
  state file, at most 30 lines.
- For the first issue only, read the sections and functions that it needs:
  `grep`, then a range; whole only the part that you change, with its
  callers, so that you see the form that it should have. Write its code and
  tests, commit, add one line to the state file, then the next issue.
- Do not read ahead for a later issue: your context is full before the first
  edit, is compacted, and you read it all again.

Do the worker loop of `AGENTS.md`. Before a push: the two checks of its step 3,
and whole each test module that you changed or that tests a function you
changed, a list of single names never: `timeout 300 cargo nextest run -p
<crate> --test <file> --locked --test-threads "$RUST_TEST_THREADS" -E
'test(/^<module>::/)'`. `<crate>` is the name of the package
(`bigbrotr-net`), `<module>` the whole path; tests at the root of the file:
no `-E`; tests in `src`: `--lib`, with a path like `migrations::views`.
Never `--workspace`, a crate or a plain `cargo test`. What has not run in
these 5 minutes is not run here: name those modules in the pull request, and
push. The train runs every test; a red one comes back as a fix, and holds
the others of its train. Each commit that is ready
for its read gets a hosted try (`docs/LOOP.md`): read the log of a red one and
repair it before the next read. After a merge
of `dev`: `cargo check --tests` and the tests of the files that had a
conflict, no more.

**Issues.**

1. Read neither the plan nor other issues unless yours name them, and do not
   run `tools/status`: yours are claimed for you. One you cannot finish, and
   each that waits for it: no `Closes` line, `gh issue edit <N>
   --remove-assignee @me`, say why.
2. Before a mechanism with states of its own is written (an epoch, a session,
   a count that is made again), give the coordinator half a page: what the
   thing is, its states, who may do what, what a kill leaves. The owner
   answers it.
   Change what the best form of your issues needs, in any lane. When a part
   that you touch has the wrong form (`AGENTS.md`, "The best form of today"),
   write that part again here, with its callers. One that is much larger than
   your issue, or that another open PR changes: one line on the gaps issue of
   its lane, with the form that you would give it, and its name in the PR body.
   A file under a lock (`ROADMAP.md`) that no issue of yours names, but the
   specification and the rows that your change makes untrue; a decision marked
   "(the owner)"; a choice that would make another product: the
   `Spec conflict:` line of `AGENTS.md`;
   push what you have first; the reason has numbers or a failing case. A RED
   issue (`... failed`) with no `Lane:` line: its lane is that of the path its
   fix touches.
3. A parked issue (`AGENTS.md`, "Build phase") is not yours: end and say so.
4. Leftovers: never drop one (`AGENTS.md`, "Where a find goes"). A new issue:
   one per lane and PR, a box per leftover, label `critical` when its lane is
   critical. A move to hardening that the review calls wrong: build it.

**Before the push**, on your whole diff. Answer the questions that it touches,
one line each in the state file: what you ran or read, and the answer.

1. Is each box met by code and a test? Which input breaks each new path?
2. Is a fact in two places, a repair laid over a repair, a line that nothing
   needs? Is there a shorter way?
3. Did the change run once through the start of the product itself (migrate,
   then the role), and not only in a test that sets the state by hand?
4. Each number, "none" and "no ...": what does it say when nothing was
   measured, the job never ran, the kind is not collected? With a filter, does
   an empty answer speak only of what was asked?
5. The first hour, day and month of a new installation; 00:30 UTC, the 1st of
   a month, January.
6. The largest case: what is the smallest piece of each statement and map, who
   decides its size, and what happens when it does not fit?
7. What stops half way (a limit, credit, a restart, a lost answer): which code
   takes it up again? None: the data is lost.
8. The page and its links as a visitor with no token; its picture before and
   after is in the PR.
9. Is each sentence true? `git grep` the names and numbers that you changed;
   run each command that the product prints.
10. Take the change out once: is the test red?

**A fix** (a PR number and the reason: the end of the gate log, "conflict",
the must-fix list of the reviewer, "box names no open issue", or "spec
answer": read the last `Spec answer:` comment, remove the `Spec conflict:`
line and the label `blocked`, then finish the issue on the answered text).
Every push gets a review of its diff.

1. Read `gh pr view <N> --json closingIssuesReferences,headRefName`,
   `gh issue view <each issue>`, `gh pr diff <N>`. Read the PR comments only for
   the log of the merge train and the "Review:" comment.
2. `gh pr checkout <N> --detach`: another worktree can hold the branch.
3. Conflict (the only case where `dev` is merged in): `git fetch origin &&
   git merge origin/dev`, resolve, keep the intent of both sides.
4. Red gate or must-fix: the change that fixes the cause, complete; a case
   added beside a rule that is wrong is no repair: write the rule again. For
   a must-fix, add the reviewer's failing input as a test, and test your
   repair for its callers, a restart, a second relay; a defect in your diff
   is fixed here, never a new issue. An open box: do it, or name its open
   leftover issue on the box line.
5. Run the two checks of step 3 of `AGENTS.md` and the test that failed. Push once:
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
