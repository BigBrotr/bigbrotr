Title: migrate asks a candidate build for the pre-upgrade backup by its version without the suffix, the tag that upgrade takes
Type: Task
Labels: critical
Milestone: v0.3
Lane: store-schema

**Goal.** `migrate` of a build whose version has a suffix (`0.2.0-next`) asks for the backup tagged `pre-0.2.0`, the tag that `upgrade --from` takes, so the upgrade of `docs/EXIT.md#v0.3` row 3 to `candidate-next` applies its migration.

**Context.** `backup_check` builds the tag `pre-{release}` (`crates/store/src/migrations/cmd.rs:271`), and `release` is `CARGO_PKG_VERSION` (`crates/store/src/migrations/mod.rs:299`). The `-next` build has the version `0.2.0-next` (`DECISIONS.md`, "The candidate builds"). `upgrade` takes the backup `pre-0.2.0` (`docs/spec/cli.md#upgrade`), `tests/acceptance/v0.3-upgrade.sh` reads `pre-${new%-next}`, and `docs/spec/deploy.md#upgrade` ("A backup before every migration") now says that the tag drops the suffix. So today, after `upgrade --from`, the `migrate` service of `dev-<sha>-next` finds record rows, a target and no backup `pre-0.2.0-next`, and exits 2: the roles never start, and row 3 and `docs/EXIT.md#v1.0` row 12 fail. `migrate::pre_backup_required` (`crates/store/tests/migrate.rs`) covers only a version with no suffix.

**Design.** In `backup_check` the tag is `pre-` and the part of `release` before its first `-`; `Options.release` stays the full version. The refusal, its `fix` and `--plan` (`MigrateDoc.backup.tag`) name that tag. Out of scope: `upgrade` (#638); the `-next` build (lane `deploy`).

**Acceptance**
- [ ] `migrate::pre_backup_suffix`, on a test database with record rows and a `file://` target, `release` `0.2.0-next`: with only a complete backup tagged `pre-0.2.0-next` (hostile: the tag with the suffix) a pending migration exits 2, names `bigbrotr backup run --tag pre-0.2.0`, and the ledger, the tables and the announcement are as before (the test's own SQL); it fails on `dev` before the change
- [ ] `migrate::pre_backup_suffix`, then: with a complete backup tagged `pre-0.2.0`, `--plan` gives `backup.tag` `pre-0.2.0` with result `Found` and the migration applies; `release` `0.2.0-rc-1` asks for `pre-0.2.0` (the first `-`)
- [ ] `migrate::pre_backup_required` passes unchanged: a version with no suffix keeps `pre-<version>`
