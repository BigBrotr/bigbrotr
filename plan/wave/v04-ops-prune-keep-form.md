Title: The prune step runner removes one month for keep as a prune_log action with what = 'keep', inside the prune pause
Type: Feature
Labels: critical
Milestone: v0.4
Lane: store-ops
Depends on: v04-schema-stats-tables

**Goal.** `store::ops::prune::keep(store, month)` removes one whole `created_at` month as a `prune_log` action with `what = 'keep'`, by the same restartable steps and inside the same pause as `prune --before`, and `finish_running` finishes such an action, so that `keep` (lane data-io) removes data only through the store.

**Context.** `docs/spec/config.md#keep` (what a month removal takes: `events`, `sightings`, `transitions` once it exists, the `samples` of the `asked_at` month; never the 3 newest months, overflow partitions, `sessions` or census checks), `docs/spec/data.md#prune-restart` (one action at a time under the lock `prune`, restartable), `docs/spec/collect.md#prune-pause`, `docs/spec/data.md#small-record` (`prune_log.what`). Today `crates/store/src/ops/prune.rs` writes and finishes only `what = 'months'` (the `prune --before` of #664). The round, its plan and its announcement are #v04-io-keep-rounds, which calls this door. The release test `prune_keeps_statistics` (`crates/store/tests/ops/prune.rs`, `docs/spec/code.md#release-tests`) gains its `keep` case from v0.4; its statistics tables are #v04-schema-stats-tables.

**Design.** The step runner of `prune --before` takes the form as a parameter: `what = 'keep'` and one month, the same partition drops, marker and checks. `finish_running` reads `running` rows of both forms. A month among the 3 newest is refused before any row is written. Out of scope: which month and when (#v04-io-keep-rounds), the other forms of v0.5.

**Acceptance**
- [ ] `prune::keep_form`: `keep(store, month)` removes the month from `events`, `sightings` and the `samples` of that `asked_at` month, writes one `prune_log` row with `what = 'keep'` that ends `done`, and leaves every other month, by the test's own SQL
- [ ] `prune_keeps_statistics` passes with one `keep` action added to its `prune --before` case: every statistics table equals its value before, and presence answers `unknown` with `removed`
- [ ] `prune::keep_restart` (fault injection): an action killed after the `sightings` drop and before the `events` drop is finished by `finish_running`
- [ ] `prune::keep_refuses_new_months`: a month among the 3 newest is refused with no `prune_log` row and nothing removed
