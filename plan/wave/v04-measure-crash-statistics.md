Title: The crash drill seeds two closed insert days and checks the statistics, author_kind, current and by_arrival each cycle; load row 3 runs with the v0.4 jobs through its hour
Type: Feature
Milestone: v0.4
Lane: measure
Depends on: #662, v04-store-seed-days, v04-app-maintain-jobs, v04-data-rebuild-run, v04-store-by-arrival-step

Replaces: #717

**Goal.** The crash drill seeds two closed insert days and after each cycle and the repair proves that every statistics table, `author_kind` and `current` among them, equals a rebuild and that `by_arrival` has every acknowledged row, with rows to compare; load test row 3 runs with the v0.4 jobs active through its hour.

**Context.** `docs/spec/code.md#crash-drill`, the v0.4 bullet and `#closed-days`: the seed of the two insert days before the start (`seed_days`, #v04-store-seed-days), the wait until the job has done both, the drill's own boot id in the `repair` checkpoint after each kill, so the repair rebuilds `author_kind` and `current` every cycle (`docs/spec/data.md#unclean-stop`). `v0.4-crash.sh` reads `statistics_differences`, `by_arrival_gaps`, `statistics_tables`, `statistics_rows`. `docs/spec/code.md#load-test` and `#closed-days`: row 3 again with the v0.4 jobs, and the two bounds on their statements.

**Design.** `tests/load/crash-drill` runs the example `seed_days` before `bigbrotr-replay crash-drill` starts its cycles; the harness then starts maintain and waits for the two days. After each cycle and the repair, it builds a reference copy of each statistics table from the record with the rebuild SQL in a scratch database, compares row checksums, counts the compared rows (`FINAL`), and compares the `by_arrival` ids with the logged acknowledged epochs. The load harness seeds for row 3 too, and queues `rebuild:<table>` of each statistics table again when the last ended, until the hour ends; then it reads the job `INSERT` rows of `system.query_log`. Out of scope: the v0.5 tables.

**Acceptance**
- [ ] `crash_drill::detects_a_statistics_difference`: one planted extra row in `relay_day` before the check fails the cycle and names the table
- [ ] `crash_drill::detects_a_missing_arrival_row`: one deleted `by_arrival` row fails the cycle
- [ ] `crash_drill::empty_statistics_fail`: a cycle whose compared tables hold no row fails (`statistics_rows` 0), also with `statistics_differences` 0
- [ ] `cycle_fields_match_code_md` passes with `statistics_rows` added to the cycle list of `crash-drill/1` (a `Spec change:` of this PR); one drill run reports `statistics_tables`, and in each cycle `statistics_differences`, `by_arrival_gaps`, `statistics_rows`, and the `job` rows `rebuild:author_kind` and `rebuild:current` `done`
- [ ] `tests/load/run --rows 3` with the v0.4 jobs passes `docs/EXIT.md#load-test` row 3 with `stats_job_s` and `stats_gap_max_s` in its report (a `Spec change:` of `code.md#load-report`) inside the bounds of `#closed-days` (estimates: a bound that working jobs miss changes there, with the measured numbers); `row3_job_measures`: two statements that overlap count once, and no statement gives 0 and 3,600
- [ ] `docs/EXIT.md#v0.4` row 9: Crash drill with the statistics, 20 cycles at 10 × live
