Title: Owner: the restructure rule of the planner names the Replaces line
Type: Task
Labels: needs-owner
Milestone: v0.1

**Goal.** `.claude/agents/planner.md` tells the planner to keep an issue that others wait for open under a `Replaces: #N` line, as `tools/next` reads it.

**Context.** A core file: no agent edits it. Its restructure rule says that the plan PR closes each issue it replaces. That makes every issue that waits for the closed number ready at once: for #505, four issues before any migration existed (`DECISIONS.md`, "A restructure replaces"). `tools/next` reads the line from PR #1023 on; the restructure of #505 used it first.

**Design.** After PR #1023 is merged: in the paragraph "A restructure", replace the text from "the body has" to "`open_issues`." with:

```
an issue that open issues wait for stays open: its new file has the line
`Replaces: #N` first in its body, and the PR of that issue closes both; the
body has `Closes #N` only for a replaced issue that no open issue waits for;
inside `open_issues`.
```

Then `tools/profile --apply` if the front matter changed, and commit to `dev` through a PR that the owner trains (`tools/merge-train --owner <PR>`).

**Acceptance**
- [ ] `grep -c 'Replaces: #N' .claude/agents/planner.md` prints `1`, and `tools/profile --check` passes (the word cap of an agent file)
