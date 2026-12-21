Title: A rebuild writes a table of the first statistics set again under a new epoch, keeps removed months, and runs each queued rebuild job
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data
Depends on: v04-data-day-steps, v04-data-monthly-runner, #689, #690, #694, #695, #697, #698

Replaces: #699

**Goal.** `jobs::stats::rebuild` writes under a new epoch the rows that the day job wrote up to D for any table of the first set, keeps removed months unless `--drop-removed`, and runs every trigger of a rebuild.

**Context.** `docs/spec/statistics.md#rebuild`: steps 1 to 7 (token `'<table>:<epoch>:m<YYYYMM>'`; step 5 copies the months of `prune_log`); a rebuild that stops starts again with a new epoch; drops: `docs/spec/data.md#drop-limits`; the trigger table. `docs/spec/cli.md#rebuild` (job lock, governor between months). `docs/spec/data.md#unclean-stop` steps 2 and 3 queue `rebuild:<table>` job rows (#620, #v04-ops-repair-host-restart); `docs/spec/data.md#canonical`: each reload of the map rebuilds every table with a relay column. `#level-raise` step 3. The table steps: #689, #690, #694, #695, #697, #698.

**Design.** `jobs::stats::rebuild::{run, trigger}`. One step-4 file per table in `crates/jobs/sql/`; `rolled_ins` reads `rolled` of the `derived` row (0 until #707). `follows`, `relay_list`, `write_relay_span`, `relay_declared`, `coverage_span` and `coverage_month` rebuild by their own step; `overlap`, `seen_only_here`, `replication_month` by `monthly::all` (#v04-data-monthly-runner). `trigger(store, now)` runs, one at a time on the go-ahead: a table with no `derived` row, a table with a relay column whose `canon` differs from the loaded map version (one path for every reload trigger), a `level_raise` mark after its wait, and each `queued` job row `rebuild:<table>`, then sets it `done`. Out of scope: who calls `trigger` (#v04-app-maintain-jobs), the command (#v04-app-maintain-rebuild), the roll-up (#707), the "rebuilding" read (#692).

**Acceptance**
- [ ] `rebuild::equals_day_job` (differential): after the day job over 3 insert days with an alias address, a late row in an old month and an event with no sighting, each table's rebuild equals what the job wrote
- [ ] `rebuild::new_epoch_tokens`: a rebuild after `TRUNCATE` writes every row (the old tokens do not skip it); `epoch` grows by one, `done_ins = D`
- [ ] `rebuild::removed_months`: after `prune --before` of a month, a rebuild keeps its rows unchanged and sets `canon_removed`; with `--drop-removed` its rows go and `canon_removed = 0`
- [ ] `rebuild::triggers`: a table with no `derived` row is built; after a map reload each table with a relay column is rebuilt with the new `canon`, and `kind_day` is not; a `level_raise` mark of `current` after its wait is rebuilt, then `done`; `queued` rows `rebuild:author_kind` and `rebuild:relay_day` end `done`
- [ ] `rebuild::restart_after_kill` (fault injection): a rebuild killed after its first month, then started again, takes a new epoch and equals one clean rebuild
