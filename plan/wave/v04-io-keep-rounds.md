Title: A keep round announces the oldest whole month that the duration or size asks for, and removes it a day later inside the prune pause
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data-io
Depends on: v04-data-jobs-runner, #664

Replaces: #713

**Goal.** `jobs::io::keep::round` removes at most the oldest whole `created_at` month that `keep` asks for, 24 h after it announced it, as a restartable `prune_log` action inside the prune pause, so that a small disk keeps collecting without losing a statistic.

**Context.** `docs/spec/config.md#keep`: a duration or a size (all ClickHouse data, `system.parts`); both remove from `events`, `sightings`, `transitions` and the `samples` of the `asked_at` months before the first kept month, with a `prune_log` row `what = 'keep'`; one month per round, announced 24 h before; the 3 newest months, overflow partitions, `sessions` and census checks never go. The announcement is the job row `keep` (`docs/spec/data.md#postgresql`, "The `keep` announcement"). `docs/spec/data.md#prune`, `#prune-restart`. The pause: `docs/spec/collect.md#prune-pause` (the reservations of plan PR #1503 on #713). The month drop of `prune --before`: #664. The key, `config check`, `init` and `status`: #v04-app-keep-key; maintain calls the round: #v04-app-maintain-jobs.

**Design.** `jobs::io::keep::{Keep, plan, round}`: `Keep` the parsed value (`"off"`, a duration, a size); `plan(store, keep, now)` gives the first kept month and the next removal, the input of `config check`; `round(store, keep, now)` first finishes a `running` `prune_log` row (`finish_running`), then writes, keeps or deletes the announcement, and drops an announced month whose time has come under the go-ahead, by the steps of `#prune-restart`. Out of scope: the other `prune` forms (v0.5), every line printed.

**Acceptance**
- [ ] `keep_removes_whole_months`: the pass value of `docs/EXIT.md#v0.4` row 11, by duration and by size
- [ ] `keep::announces_first`: a round writes the job row `keep` and drops nothing; the drop happens only on a round 24 h later by the test clock, with the `samples` of that `asked_at` month; a longer `keep` before then deletes the row and drops nothing
- [ ] `keep::short_and_small`: `plan` refuses a duration below 3 months; a size that the 3 newest months exceed removes nothing and says so
- [ ] `keep::restart_after_crash` (fault injection): a round killed after the `sightings` drop and before the `events` drop is finished by the next round; a round whose pause backend was ended leaves the row `running`, and the next round ends it `done` before it picks a month
- [ ] `prune_keeps_statistics` passes with one `keep` round added to its `prune --before` case (`docs/spec/code.md#release-tests`)
- [ ] `keep::removed_id_comes_back`: a copy of a removed id that comes back after `done` brings its body, and `doctor` exits 0
