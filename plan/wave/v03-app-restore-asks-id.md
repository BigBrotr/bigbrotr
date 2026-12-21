Title: restore on a terminal prints what it will restore and asks for the backup id, as prune asks for its answer
Type: Feature
Milestone: v0.3
Lane: app

**Goal.** A person who runs `bigbrotr restore <id>` on a terminal sees what will be restored and confirms by typing the backup id; a script still needs `--confirm=<id>`.

**Context.** `crates/bigbrotr/src/main.rs:102-105` sends `restore` to the store path, which refuses without `--confirm` with exit 2 on a terminal too. Spec: `docs/spec/cli.md` (the rule: an action that deletes data or changes the installation asks for the object name on a terminal and takes `--confirm=<name>` in a script), `docs/spec/cli.md#backup` (the example: "Restore backup … into clickhouse … ? Both are empty ✓ / Type the backup id to confirm:"; a tag stands for the id, and the confirmation is the id). The dialog of `prune` on a terminal: `crates/bigbrotr/src/prune.rs`. Two boxes of #2168 touch the same path (a test of `restore <id>` without `--confirm` outside a terminal; the type of the refusal).

**Design.** On a terminal with no `--confirm`: resolve the id or tag, read the manifest and both engines with the checks of a run and nothing written, print the plan line and the empty check, ask "Type the backup id to confirm:", and run as with `--confirm=<id>` when the answer equals the id. A wrong answer or the end of input exits 2 and changes nothing, with `--confirm=<id>` in the fix. Engines that are not empty give the refusal of the example before any question. Outside a terminal nothing changes. Hostile, race and restricted cases: an answer with control characters or of 10,000 bytes (refused, never echoed raw); data written into ClickHouse between the question and the answer (the run checks again and refuses); a target that the user cannot read (exit 1 before the question).

**Acceptance**
- [ ] `restore::asks_on_terminal` (pseudo-terminal, real engines, a `file://` backup): the plan line names the id, the tag, the partitions and the size; typing the id restores, and `doctor` exits 0 after
- [ ] `restore::wrong_answer_changes_nothing`: a wrong id and an end of input each exit 2, and both engines stay empty (the test's own counts)
- [ ] `restore::not_empty_before_question`: with events in ClickHouse the refusal of the example comes before any question, exit 2
- [ ] `restore::tag_needs_id`: `restore <tag>` on a terminal takes only the id as the answer, not the tag

Harden-phase boxes: on #2116 (build first, 2026-12-21).
