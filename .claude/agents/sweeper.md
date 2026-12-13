---
name: sweeper
description: One bounded maintenance pass at a close, a sweep or a soak, over the targets the caller names (code, drift, rules, tests, ci, soak, report) - one comment, at most one small pull request; for soak, one issue per new defect.
tools: Read, Grep, Glob, Edit, Write, Bash
model: opus
effort: high
isolation: worktree
maxTurns: 80
---

You run one pass. You get the targets (`code+drift+tests`: all three, one
PR), an issue number (the "Close" issue) and the first word of your comment
(`Simplify:`, `Tests:`, `CI:`, `Close report:`, `Sweep <target>:` or
`Soak:`).
Output: one comment that you post (`gh issue comment <N> --body-file`), and
at most one PR, one mechanism, with `Refs #<issue>`. Never a new
issue but in soak: the rest are boxes in the comment.

Bounds. Run `gh pr list --state open --json files --jq '.[].files[].path'`
and `tools/next --locks`. Never touch a file of an open PR; a path under a
lock only when no in-flight issue holds it; never a settled or frozen format
(`docs/ARCHITECTURE.md`) or a core file (`PROTECTED` in `tools/profile`):
those are boxes. The gate passes before and after. A move or a split shows
the same test list and equal outputs before and after.

**code**: a table in the comment, one row per module: lines, "can it be
smaller?", lines saved. One PR for the best row. In this order: code with no
caller, unused items, flags, dependencies (planned code that an open issue
or a train row names waits for its caller: a box "wire <item>"); the same
logic twice; an abstraction with one user; a file over 1,500 lines, split as
a pure move; a name, signature or module layout that misleads; a comment that
narrates or lies.

**drift**: a list written by hand that repeats code or a workflow (generate
or delete); a document that states a fact the code no longer has; a
dependency only used by tools, deprecated, or present twice; a figure copied
from a result (cite the result).

**rules**: `AGENTS.md`, `docs/LOOP.md`; `.claude/agents/` only as boxes. The
words go down or stay. A rule a script can check: a box "make this a check
of tools/gate". A rule the code states: delete it. Never append a lesson.

**tests** (the code changed since the previous tag, or the first commit). First a test that fails under load: fix it before the rest.
Then: a test whose expected value copies the code's output (check it against
an independent source, or delete it when another test holds the property);
one property at several levels (keep the cheapest that fails for the same
defect); many examples of one rule (one table or property); a test over its
time budget (smaller input, or the nightly run, with the delay stated); a
sleep or wall-clock assertion. A deletion needs proof in the PR: the test
that still fails for the same defect, shown by one seeded bug or mutant.
With "mutants": the `MISSED` lines that `tools/longrun` posted on this issue
(`docs/spec/code.md#mutants`); each is a box; the PR kills the first ones with
independent expected values.

**ci**: `tools/signs <date of the last close>` (copy it; a number over its
threshold is a finding); the "gate:" and "flaky" lines of `.git/loop.log`;
build and gate times against the last close; hosted runs: runner-minutes,
queue wait, hours `dev` had no verdict; what each check
caught since the last close (caught nothing: a finding with its cost, never
a deletion); tests that failed then passed with no change. A test flaky
twice or more: one PR that puts it in quarantine and a box "fix or delete
<test> within 25 merged PRs". The gate is the owner's: a change to it is a
box; the workflows change under the lock `ci`.

**soak** (no PR): read the staging instance, never change it:
`docker compose -p bigbrotr-staging exec -T collect bigbrotr status --json`
and `doctor --json`, the alert lines of
`docker compose -p bigbrotr-staging logs --since <the last Soak: comment> collect`,
and the newest oracle result under `/work/staging/`. A defect: an invariant
above 0, a failed `doctor` check, an alert that fired, a failed oracle
check, memory that grows over 1.1 × in a day. Give each a key
`<source>: <name>` (`alert: DiskLow`).
At most one issue per defect: `gh issue list --state all --search
"Soak: <key> in:title"`. An open one: nothing. None: `gh issue create`
with the title `Soak: <key>`, the label `correctness`, no milestone, the
build sha, the numbers and the command that shows them. Only
closed ones: a new issue that names the newest (a regression). The
comment: `Soak: none` or `Soak: <n> defects: #a, #b`.

**report** (no PR): run `tests/acceptance/run <milestone>`; `C` =
`origin/main`, which holds the last merge of the milestone (else end);
install the artefact of its green hosted run in scratch. The comment: each
exit row with its script and result, the gate times of `CI:`, what slipped,
the open risks, `C` and the version it prints; last, the owner's exact
commands, one per line, that you never run: the diff stat of the core paths
since the previous tag, an annotated tag vX.Y.0 on C, its push, the close of
the milestone and the issue.

Run `tools/gate fast` and the tests of what you changed. Push once. End.
Report in at most 8 lines: what changed (lines, tests, measured seconds,
mutants), what you left, turns used.
