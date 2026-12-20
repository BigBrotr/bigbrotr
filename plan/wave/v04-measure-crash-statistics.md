Title: The crash drill seeds two closed insert days and checks the statistics, author_kind, current and by_arrival each cycle; load row 3 runs with the day job
Type: Feature
Milestone: v0.4
Lane: measure
Depends on: #662, v04-store-seed-days, v04-app-maintain-jobs, v04-data-rebuild-run, v04-store-by-arrival-step

Replaces: #717

**Goal.** The crash drill seeds two closed insert days, lets maintain's job do them, and after each cycle and the repair proves that every statistics table, `author_kind` and `current` among them, equals a rebuild and that `by_arrival` has every acknowledged row, with rows to compare in each cycle; load test row 3 runs again with the day job on the same seed.

**Context.** `docs/spec/code.md#crash-drill`: ClickHouse data on LazyFS, 20 cycles at 10 × live; the v0.4 bullet and `#closed-days`: the seed of the two insert days before the start (`seed_days`, #v04-store-seed-days), the wait until the job has done both (`done_ins`), a boot id of the drill's own written into the checkpoint of the job row `repair` after each kill, so step 3 of the repair rebuilds `author_kind` and `current` every cycle (`docs/spec/data.md#unclean-stop`). `v0.4-crash.sh` reads `statistics_differences`, `by_arrival_gaps`, `statistics_tables`, `statistics_rows`. Pass value: `docs/EXIT.md#v0.4` row 9. `docs/spec/code.md#load-test`: a release that adds a background job passes row 3 again with that job active, on the same seed. The drill: #662; maintain runs the jobs: #v04-app-maintain-jobs; the reference: the rebuild SQL of #v04-data-rebuild-run.

**Design.** `tests/load/crash-drill` runs the example `seed_days` before `bigbrotr-replay crash-drill` starts its cycles; the harness then starts maintain and waits for the two days. After each cycle and the repair, it builds a reference copy of each statistics table from the record with the rebuild SQL in a scratch database, compares row checksums, counts the compared rows (`FINAL`), and compares the `by_arrival` ids with the logged acknowledged epochs. The load harness does the same seed for row 3. Out of scope: the v0.5 tables.

**Acceptance**
- [ ] `crash_drill::detects_a_statistics_difference`: one planted extra row in `relay_day` before the check fails the cycle and names the table
- [ ] `crash_drill::detects_a_missing_arrival_row`: one deleted `by_arrival` row fails the cycle
- [ ] `crash_drill::empty_statistics_fail`: a cycle whose compared tables hold no row fails (`statistics_rows` 0), also with `statistics_differences` 0
- [ ] `cycle_fields_match_code_md` passes with `statistics_rows` added to the cycle list of `crash-drill/1` (a `Spec change:` of this PR); one drill run reports `statistics_tables`, and in each cycle `statistics_differences`, `by_arrival_gaps`, `statistics_rows`, and the `job` rows `rebuild:author_kind` and `rebuild:current` `done`
- [ ] `tests/load/run --rows 3` with the day job on the seeded days passes the pass values of `docs/EXIT.md#load-test` row 3
- [ ] `docs/EXIT.md#v0.4` row 9: Crash drill with the statistics, 20 cycles at 10 × live
