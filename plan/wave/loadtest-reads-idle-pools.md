Title: The load test reads every byte pool of collect at idle after its last row, and the container and start time of collect at both ends of the run
Type: Task
Milestone: v0.2
Lane: measure
Depends on: #518, #604, collect-pool-gauges, owner-loadtest-idle-pools

**Goal.** Before the harness stops collect at the end of a load test run, it brings collect to idle and writes into `report.json` the bytes of each pool, and the container id and start time of collect read after `up` and at the idle reading, so `tests/acceptance/v0.2-idle-pools.sh` judges `docs/EXIT.md#v0.2` row 10.

**Context.** From #1030. A leaked permit never comes back, so one reading after the last row sees every leak of the one collect process. Every start of a process gives a new `State.StartedAt`, a recreated container a new `Id`; `RestartCount` goes back to 0 at a `docker restart` (measured, Docker 29.10.1). Idle and the measures: `docs/spec/flow.md#idle-pools`, `docs/spec/code.md#load-report` (row `idle`). The check: #owner-loadtest-idle-pools.

**Design.** After `up`, before the first step or row, the harness reads `{{.Id}} {{.State.StartedAt}}` of the collect container (`docker inspect`) and writes `collect_container` and `collect_started_ms` with `at` = `start`. After the last row it stops the replay server, waits until `bb_store_cold_bytes` is 0, then one quiet minute (at most 10 min; a timeout is a harness error that names the gauge), scrapes `/metrics` once, writes one `pool_bytes` per pool with `during` = the last row (none in a run without rows, as `--quick`), and both collect measures with `at` = `idle`. It compares nothing: the script judges. No collect container, or a scrape without the family or one of the three pools, is a harness error, never a 0. Box 2: a test service that exits once, then stays up (`docker kill` starts no restart policy; the product image has no shell). Out of scope: rows 6 and 7 (v0.3).

**Acceptance**
- [ ] `loadtest::idle_pools_from_scrape`: a scrape text with `bb_core_permits_bytes{pool="history"} 4096` gives the measure 4096 for `history`; a text without the family, or without the `message` series, is an error, not a measure
- [ ] `loadtest::every_start_of_a_service_changes_its_reading`, against a Compose stack of the test: two readings with no restart between them are equal; a restart by the restart policy and a `docker restart` each change `collect_started_ms` and keep `collect_container`; a recreated service changes `collect_container`; no container is an error, not a measure
- [ ] `tests/load/run --quick` prints the line `idle  live <n> · history <n> · message <n> · started <ms> <ms>`, and its `report.json` has the three `pool_bytes` measures and the four collect measures
- [ ] `tools/longrun loadtest` writes `pool_bytes` once per pool with `during` 5, and `sh tests/acceptance/v0.2-idle-pools.sh` passes on that report
