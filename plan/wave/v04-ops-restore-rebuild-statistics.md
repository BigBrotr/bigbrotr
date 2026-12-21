Title: restore queues a rebuild of every statistics table, and its text and document say that maintain rebuilds them
Type: Feature
Labels: critical
Milestone: v0.4
Lane: store-ops
Depends on: #1996

**Goal.** After a restore the statistics tables are computed again from the restored record, as `docs/spec/statistics.md#rebuild` lists "a restore" among the triggers of a rebuild.

**Context.** `crates/store/src/ops/restore.rs:631` marks only the insert days of the locators (`marked_day`) and queues no `rebuild:<table>` row, and no open issue holds the trigger. Spec: `docs/spec/statistics.md#rebuild` (the trigger table: a restore rebuilds every table but `rank_runs`, which the backup brings back), `docs/spec/deploy.md#restore` (step 8: maintain rebuilds the statistics tables from the rows that `restore` queued; changed by this plan), `docs/spec/cli.md#backup` (the `derived` line and the key `statistics_queued` of `bigbrotr.restore/1`; changed by this plan), `docs/spec/data.md#unclean-stop` step 2 (a `rebuild:<table>` job row). The rows are run by `jobs::stats::rebuild::trigger` (#1996), which maintain calls (#2001); `prune --import` (#720) queues the same rows. Plan PR #2146 (design L, open) keeps the trigger table and these rows.

**Design.** After the reconcile step `restore` reads the restored `derived` rows and writes one `queued` job row `rebuild:<table>` for each table but the locators and `rank_runs`, with no second row while one is queued. One door for this and #720: `ops::rebuild::queue_statistics(&Store, except)`. `bigbrotr.restore/1` gains `statistics_queued` (the table names), and the text prints `derived    locators and statistics tables: maintain rebuilds them after start`. Hostile, race and restricted cases: a `derived` row whose table name is not a known statistics table (not queued, named in the text); a restore of a backup with no statistics table (nothing queued); a `job` insert that fails (the restore exits 1 and says that the rebuilds are not queued, with the command `bigbrotr maintain rebuild <table>`).

**Acceptance**
- [ ] `restore::queues_statistics_rebuild` (real engines, a `file://` backup of a record with three statistics tables in `derived`): after `restore` the `job` table holds one `queued` row `rebuild:<table>` per table and none for a locator or `rank_runs`, read by SQL; `statistics_queued` names the same tables
- [ ] `restore::no_statistics_no_row`: a backup with no `derived` row of a statistics table queues no row, and the text names only the locators
- [ ] `restore::text_names_statistics`: the text has the `derived` line of `docs/spec/cli.md#backup`, and the document validates against `crates/store/schemas/restore-1.json`
- [ ] `restore::queued_rows_run`: after `restore`, one `jobs::stats::rebuild::trigger` takes each queued row and ends it `done`, and the `derived` row of each table is `ok` again

Harden-phase boxes: on #2115 (build first, 2026-12-21).
