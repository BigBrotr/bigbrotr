Title: doctor --strict, backup list --from, restore --dry-run, and the texts of a missing target and of a stopped restore
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store-ops

**Goal.** The care commands of v0.3 have the flags and the texts of `docs/spec/cli.md#doctor` and `#backup`.

**Context.** `docs/spec/cli.md#command-tree` (`doctor [--full] [--strict]`, `backup list [--from URL]`, `restore <id> [--from URL] [--dry-run]`), `#backup` (the paragraph on `backup list`, `--from`, `restore --dry-run` and the stopped restore), `#rules` (`--dry-run`; one name for one thing), `docs/spec/deploy.md#restore` step 6. Seen on 2026-12-22 (`crates/store/src/ops/`): `doctor --strict` is `unexpected argument`, though the exit table has it since v0.1; `backup list` with no target says `the backup was refused … nothing was written`, for a read; `restore --list` is a second way to list backups; a `restore` on engines that hold the rows of its own stopped run says only "not empty".

**Design.** `doctor --strict` exits 3 when a warning is in `findings`. `backup list` takes `--from URL` by the rule that `restore --from` has (an `s3://` URL while `.env` names no target; the target of the host or exit 2 once it does), and `restore --list` goes with its tests. `backup list` with no target and no `--from` is the problem `no-backup-target`, exit 2, with the two steps that set one. `restore --dry-run` does every check up to the question (the backup exists, the schema is known, both engines are empty), prints the plan and writes nothing, also no named collection. `restore` on engines that are not empty reads whether a `restore` wrote there (the mark: a PostgreSQL table `restore_mark` with the backup id, created before the first write and dropped after the last; it is outside the schema file, as it lives only on engines with no installation yet) and then says that a restore does not continue, with the steps of the spec. Out of scope: a restore that continues (v1.0), the look of the texts (#v03-app-ops-texts).

**Acceptance**
- [ ] `doctor::strict_counts_warnings`: with collect stopped, `doctor` exits 0 and `doctor --strict` exits 3
- [ ] `backup::list_from_before_env`: with no target in the environment, `backup list --from s3://…` lists the backups; with a target set, another `--from` exits 2; `restore --list` exits 2
- [ ] `backup::list_without_target`: exit 2, the problem `no-backup-target`, the text of `cli.md#backup`
- [ ] `restore::dry_run_writes_nothing` (real engines): the plan names the backup, its partitions and size; both engines and `system.named_collections` are unchanged
- [ ] `restore::stopped_restore_is_named`: a `restore` that failed after its first table (the target is gone), then run again, exits 2 with `a restore of <id> stopped here`
