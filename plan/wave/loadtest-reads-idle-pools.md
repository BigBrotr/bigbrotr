Title: The load test reads every byte pool of collect at idle after its last row, and the restarts of the collect container
Type: Task
Milestone: v0.2
Lane: measure
Depends on: #518, #604, collect-pool-gauges, owner-loadtest-idle-pools

**Goal.** Before the harness stops collect at the end of a load test run, it brings collect to idle and writes the bytes of each pool and the Docker `RestartCount` of the collect container into `report.json`, so `tests/acceptance/v0.2-idle-pools.sh` judges `docs/EXIT.md#v0.2` row 10.

**Context.** The load test part of #1030. Not after each step: history runs through the steps, so a pool is never idle there; a leaked permit never comes back, so one reading after the last row sees every leak of the one collect process (row 4 stops ClickHouse, row 5 has the hostile relays). A process that ends by itself (a panic, then a restart by Compose) has no reading, so the report carries Docker's count of restarts. Idle and the measures: `docs/spec/flow.md#idle-pools`, `docs/spec/code.md#load-report` (row `idle`: `pool_bytes` with keys `pool` and `during`, and `collect_restarts`). The check: #owner-loadtest-idle-pools.

**Design.** After the last row the harness stops the replay server, waits until `bb_store_cold_bytes` is 0 and then one quiet minute (at most 10 min; a wait that times out is a harness error that names the gauge), scrapes `/metrics` once and writes one measure per pool with `during` = the last row of the run (no `during` in a run without rows, as `--quick`). It then reads the collect container with `docker inspect`: a container id other than the one at the start of the run is a harness error; else its `RestartCount` is the measure `collect_restarts`. A scrape without the family `bb_core_permits_bytes`, or without one of the three pools, is a harness error, never a 0. Out of scope: rows 6 and 7 (v0.3).

**Acceptance**
- [ ] `loadtest::idle_pools_from_scrape`: a scrape text with `bb_core_permits_bytes{pool="history"} 4096` gives the measure 4096 for `history`; a text without the family, or without the `message` series, is an error, not a measure
- [ ] `loadtest::collect_restarts_from_docker`: against a Compose stack of the test, a collect container that is killed and restarted by its restart policy gives `collect_restarts` 1; a container recreated under the same service is an error, not a measure
- [ ] `tests/load/run --quick` prints the line `idle  live <n> · history <n> · message <n> · restarts <n>` and writes the three `pool_bytes` measures and `collect_restarts` into its `report.json`
- [ ] `tools/longrun loadtest` (steps 1, 10, 50, 100 and rows 3 to 5) writes `pool_bytes` once per pool with `during` 5 and `collect_restarts`, and `sh tests/acceptance/v0.2-idle-pools.sh` passes on that report
