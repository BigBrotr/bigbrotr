Title: restore queues a rebuild of every statistics table, and its text and document say that maintain rebuilds them
Type: Feature
Labels: critical
Milestone: v0.4
Lane: store-ops
Depends on: #1996

**Goal.** After a restore the statistics tables are computed again from the restored record, as the trigger table of `docs/spec/statistics.md#rebuild` asks.

**Context.** `docs/spec/statistics.md#rebuild` (the trigger "a restore": every table but `rank`, `rank_runs` and `headline_log`; the step `marked` has no table), `docs/spec/deploy.md#restore` (step 8), `docs/spec/cli.md#backup` (the line `derived`, the key `statistics_queued`). Today `restore` marks the insert days of the locators only (`crates/store/src/ops/restore.rs`, `orphans`), and no open issue holds this trigger. `jobs::stats::rebuild::trigger` (#1996) runs each `queued` row `rebuild:<table>` and ends it `done`, and maintain calls it (#2001). `prune --import` (#720) queues the same rows.

**Design.** In the transaction that loads the PostgreSQL files (`load_postgres`), after the sequences are moved, `restore` reads `derived` and queues `rebuild:<table>` for each row but the locators, `rank`, `rank_runs`, `headline_log` and `marked`, with `job::queue`, which adds no second row while one waits: the rows are there with the tables or not at all. One function of `store::ops::rebuild` gives this list to `restore` and to #720. `bigbrotr.restore/1` gains `statistics_queued`, the names in order. A row of `derived` whose name this build does not know as a table is not queued, and the text names it. Out of scope: the rebuild itself (#1996).

**Acceptance**
- [ ] `restore::queues_statistics_rebuild` (real engines, a `file://` backup of a record with three statistics tables, a locator, `rank_runs` and `marked` in `derived`): after `restore` the `job` table holds one `queued` row for each of the three and for no other, read by SQL; `statistics_queued` names the same three
- [ ] `restore::no_statistics_no_row`: a backup with no statistics table in `derived` queues no row, and the line `derived` names the locators only
- [ ] `restore::text_names_statistics`: the text has the line `derived` of `docs/spec/cli.md#backup`, and the document passes `crates/store/schemas/restore-1.json`

Harden-phase box: on #2115 (build first, 2026-12-21).
