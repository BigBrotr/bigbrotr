Title: restore on a terminal prints what it will restore and asks for the backup id, as prune asks for its answer
Type: Feature
Labels: critical
Milestone: v0.3
Lane: app, store-ops

**Goal.** A person who runs `bigbrotr restore <id>` on a terminal sees what will be restored and confirms by typing the backup id; a script still needs `--confirm=<id>`.

**Context.** `crates/bigbrotr/src/main.rs:102-105` sends `restore` to the store path, which refuses without `--confirm` on a terminal too. `ops::restore::run` (`crates/store/src/ops/restore.rs:204`) checks the confirmation before the private `empty` check, so the CLI cannot read the plan without a run. Spec: `docs/spec/cli.md` (a destructive action on a terminal asks for the object name), `docs/spec/cli.md#backup` (the example "Type the backup id to confirm:"; the confirmation is the id). The dialog of `prune`: `crates/bigbrotr/src/prune.rs`. #2168 has two boxes on the same path (outside a terminal; the type of the refusal).

**Design.** A store-ops door `ops::restore::plan(&Store, &Target, id) -> Result<Plan, Error>`: it resolves the id or tag, reads the manifest, checks the schema and that both engines are empty, takes no lock and writes nothing; `run` calls it first (one path) and keeps its `empty` check under the lock `backup`. The CLI gets the URL of its target from `from_target` (`restore.rs:112`). On a terminal with no `--confirm`: call `plan`, print the plan line and the empty check, ask "Type the backup id to confirm:", and run as with `--confirm=<id>` when the answer equals the id. A wrong answer or the end of input exits 2, with `--confirm=<id>` in the fix. Outside a terminal nothing changes. Hostile, race, restricted: an answer with control characters or of 10,000 bytes (refused, never echoed raw); data written between question and answer (the run checks again, refuses); an unreadable target (exit 1 before the question).

**Acceptance**
- [ ] `restore::asks_on_terminal` (pseudo-terminal, real engines, a `file://` backup): the plan line names the id, the tag, the partitions and the size; typing the id restores, and `doctor` exits 0 after
- [ ] `restore::wrong_answer_changes_nothing`: a wrong id and an end of input each exit 2, and both engines stay empty (the test's own counts)
- [ ] `restore::not_empty_before_question`: with events in ClickHouse the refusal of the example comes before any question, exit 2
- [ ] `restore::plan_writes_nothing` (real engines): `plan` names the id, tag, partitions and size of the manifest, or on engines with events the refusal of `run`; both engines and `job` keep their counts (the test's own SQL)
- [ ] `restore::tag_needs_id`: `restore <tag>` on a terminal takes only the id as the answer, not the tag

Harden-phase boxes: on #2116 (build first, 2026-12-21).
