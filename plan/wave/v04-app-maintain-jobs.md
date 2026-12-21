Title: maintain runs the day job, the monthly runner, the roll-up, keep and the queued rebuilds from its job table, each on the go-ahead
Type: Feature
Milestone: v0.4
Lane: app
Depends on: #625, v04-data-day-steps, v04-data-monthly-runner, #707, v04-io-keep-rounds, v04-data-rebuild-run, v04-ops-repair-host-restart, v04-store-go-ahead-alone, v04-schema-collect-never-ran

**Goal.** `bigbrotr maintain` runs the statistics jobs of v0.4 and `keep` as rows of the job table of #625, so that an installation computes its statistics, removes what `keep` asks for and rebuilds after a host restart with no command of the user.

**Context.** `docs/spec/cli.md#command-tree` (maintain: "statistics jobs and `keep` (v0.4)"); #625 builds the 10 s tick and the fixed job table (name, due rule, needs go-ahead; one heavy job at a time, in its own task) and leaves "statistics steps and `keep` (v0.4)" out. The jobs: `jobs::stats::day::run` (#v04-data-day-steps; at 00:15 UTC, then every 5 min, `docs/spec/statistics.md#day-job`), `jobs::stats::monthly` (#v04-data-monthly-runner, on a closed day), the roll-up (#707, `#roll-up`), `jobs::io::keep::round` (#v04-io-keep-rounds, once a day at the hour for heavy jobs, `docs/spec/config.md#keep`), `jobs::stats::rebuild::trigger` (#v04-data-rebuild-run: queued `rebuild:<table>` rows, a missing `derived` row, a `level_raise` mark). The repair queues the rebuilds of a host restart (#v04-ops-repair-host-restart). With collect stopped, the go-ahead comes from a tick of the job (#v04-store-go-ahead-alone).

**Design.** New rows in the job table of `crates/bigbrotr/src/maintain.rs` with their due rules; the status row lists each in `next`. Each job asks the go-ahead before each block inside its own function, so maintain adds no check. Out of scope: the jobs themselves, the `keep` key and its status line (#v04-app-keep-key).

**Acceptance**
- [ ] `maintain::statistics_jobs` (injected clock): over one simulated day with a closed day, the day job runs once at 00:15 UTC and at the 5-min checks only while a day is due; the monthly runner runs on the first closed day after a month ends; `keep` runs once at the hour for heavy jobs
- [ ] `maintain::host_restart_rebuilds` (fault injection): a checkpoint of the job row `repair` with another boot id makes maintain rebuild `author_kind` and `current`, and both equal a build from the record by the test's own SQL
- [ ] `maintain::jobs_without_collect`: on a new database where collect never ran (#v04-schema-collect-never-ran), with no `governor` row, the day of an import closes, its day job runs, and its tables equal a rebuild
- [ ] `maintain::no_heavy_step_without_go_ahead` passes with the new jobs: with `bulk = pause` and collect running, `system.query_log` shows no job `INSERT` from `admin`
