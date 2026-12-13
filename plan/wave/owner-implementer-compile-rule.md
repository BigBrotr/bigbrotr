Title: Owner: the implementer's rules name the compile rule
Labels: needs-owner
Milestone: v0.1

**Goal.** `.claude/agents/implementer.md` names the compile rule, so that an implementer whose new enum variant breaks a `match` of another lane repairs the arm in its own PR and does not stop on a spec conflict.

**Context.** PR #1083 (#506) stopped after `Review: no must-fix`: its three new `bigbrotr_store::Error` variants need three arms in `store_problem` (`crates/bigbrotr/src/main.rs`, lane `app`), and step 2 of "An issue" says of a file of another lane "do not edit it". The rule and its bounds: `docs/spec/code.md#compile-rule`; the measured numbers: `DECISIONS.md`, "The compile rule". The file is a core file (`PROTECTED` in `tools/profile`), so only the owner changes it. Until then each new case costs one `replan` round: the planner answers `no change` and names the rule. No issue waits for this one.

**Design.** In `.claude/agents/implementer.md`, "An issue", step 2, after the sentence that ends with `"Hardening" issue of that lane.`, add:

```
   The compile rule (`docs/spec/code.md#compile-rule`): your new enum
   variant or changed signature stops a file of another lane from compiling.
   Then change only the lines that the compiler error names, add no function,
   type or test there, and write `Other lane: <path>: <error code>: <what>`
   in the PR body. A repair that needs more is a spec conflict.
```

The words "One exception, the erratum path" that follow become "A second exception, the erratum path". Out of scope: `AGENTS.md`, the reviewer (no step of mode pr reads lanes), the tools (no tool reads the paths of a PR against its lanes).

**Acceptance**
- [ ] `grep -c "compile rule" .claude/agents/implementer.md` prints 1 or more
- [ ] `tools/profile --check` passes (the cap of 900 words per agent file; 721 now)
