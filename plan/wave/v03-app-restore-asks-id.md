Title: restore on a terminal prints what it will restore and asks for the backup id, as prune asks for its answer
Type: Feature
Milestone: v0.3
Lane: app
Depends on: #2437

**Goal.** A person who runs `bigbrotr restore <id>` on a terminal sees what will be restored and confirms with the backup id; a script still needs `--confirm=<id>`.

**Context.** `docs/spec/cli.md#rules` (a destructive action on a terminal asks for the name of its object), `#backup` (the example "Type the backup id to confirm:"; the answer is the id, also when the command names the backup by its tag). Today `restore` on a terminal refuses without `--confirm`, as in a pipe. #2437 builds `restore --dry-run`, which does every check up to the question and writes nothing: that is the plan to print. The dialog of `prune` is `crates/bigbrotr/src/prune.rs`; the shared one, which `relay block` uses, is `cli::fail::Action` (`confirm`, `ask`). #2168 has two boxes on the same path: the refusal outside a terminal, and its problem type.

**Design.** `prune` and `restore` both take the question from `cli::fail::Action`, so no third form exists: run the dry run, print its plan, ask, and run with `--confirm=<answer>`. For `restore` the prompt names the id and the run checks the answer against the id of the plan. The run does every check of the plan again, so rows written between the question and the answer refuse it. A refusal of the plan (engines not empty, an unknown id, an unreadable target) comes before any question. An answer of 10,000 bytes or with control characters is refused and never echoed. A wrong answer and the end of input exit 2, with the whole command and `--confirm=<id>` as the way forward.

**Acceptance**
- [ ] `restore::asks_on_terminal` (pseudo-terminal, real engines, a `file://` backup): the plan names the id, the tag, the partitions and the size; the id typed restores, and `doctor` exits 0 after it
- [ ] `restore::wrong_answer_changes_nothing`: a wrong id, the tag in place of the id, and the end of input each exit 2, and both engines stay empty (the test's own counts)
- [ ] `restore::refusal_before_question`: with events in ClickHouse, and with an unknown id, the refusal comes with no question

Harden-phase box: on #2116 (build first, 2026-12-21).
