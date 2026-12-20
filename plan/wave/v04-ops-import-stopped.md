Title: A prune that removes events and the day closure wait until each import has stopped, its last insert included
Type: Feature
Labels: critical
Milestone: v0.4
Lane: store-ops
Depends on: v04-store-import-writer

**Goal.** The prune's wait of step 3 and `doctor::closed_days` take an import as stopped only when no session holds its job lock and no insert with an import id of that run runs, so that no row of a killed or paused import lands after a drop or in a closed day.

**Context.** `docs/spec/collect.md#prune-pause` step 3: from v0.4 the prune also waits until every import with a `running` job row has stopped, with the bound of 300 s; tests `prune::waits_for_an_import`, `prune::waits_for_a_killed_import_insert`. `docs/spec/data.md#writer-stopped`, "The import id" (`import_stopped(run)` of the store, #v04-store-import-writer). `docs/spec/statistics.md#day-job`: an import has stopped by the same rule. A killed collect's insert landed 6.7 to 47.5 s after the kill (#1454). `crates/store/src/ops/prune.rs` (`Pause::take`, `writer_stopped`) and `store::ops::doctor::closed_days` (#1577), which the day job calls (#1580). The `DECISIONS.md` row "An import pauses for a prune that removes bodies".

**Design.** `writer_stopped` of the prune reads the `running` job rows `import:<N>` and waits for each by `import_stopped`; at the bound it gives up as for collect (`Err(CollectLocked)` names the import). `closed_days` keeps day *d* open while a run with rows of *d* has not stopped. Out of scope: the pause of the import itself, `prune --import` (#720).

**Acceptance**
- [ ] `prune::waits_for_an_import`: a prune with an import holding its lock between blocks waits; the import ends its block and frees the lock; the prune runs and the import goes on after `done`; no row of the removed month that the import wrote before its pause is left, by the test's own SQL
- [ ] `prune::waits_for_a_killed_import_insert` (fault injection): an import killed during a 400,000-row `events` insert: the prune removes nothing until that insert has ended, and no row of the removed month lands after `done`
- [ ] `prune::gives_up_on_a_stuck_import`: a query with an import id of a `running` run that outlasts the bound of the test (the parameter of `Pause::take`) makes the prune give up with no `prune_log` row and `prune_pause` free
- [ ] `doctor::killed_import_keeps_day_open`: a killed import's insert of day *d* still running keeps *d* open in `closed_days`; it closes once the insert has ended
