Title: The load test reads every byte pool of collect at idle, at the end of each collect process of the run
Type: Task
Milestone: v0.2
Lane: measure
Depends on: #518, #604, collect-pool-gauges

**Goal.** Before the harness stops a collect process of the load test, it brings collect to idle and writes the bytes of each pool into `report.json`, so `tests/acceptance/v0.2-loadtest.sh` judges `docs/EXIT.md#v0.2` row 10.

**Context.** The load test part of #1030. Not after each step: history runs through the steps, so a pool is never idle there; a leaked permit never comes back, so one reading at the end of a process sees every leak of every row that process ran (row 4 stops ClickHouse, row 5 has the hostile relays). Idle and the measure: `docs/spec/flow.md#permits`, `docs/spec/code.md#load-report` (row `idle`, name `pool_bytes`, keys `pool` and `during`). The harness already samples `/metrics` of collect (#518). The check: #owner-loadtest-idle-pools.

**Design.** At the end of each collect process the harness stops the replay server, waits until `bb_store_cold_bytes` is 0 and then one quiet minute (at most 10 min; a wait that times out is a harness error that names the gauge), scrapes `/metrics` once and writes one measure per pool with `during` = the last row that process ran. A scrape without the family `bb_core_permits_bytes`, or without one of the three pools, is a harness error, never a 0. Out of scope: rows 6 and 7 (v0.3).

**Acceptance**
- [ ] `loadtest::idle_pools_from_scrape`: a scrape text with `bb_core_permits_bytes{pool="history"} 4096` gives the measure 4096 for `history`; a text without the family, or without the `message` series, is an error, not a measure
- [ ] `tests/load/run --quick` prints the line `idle  live <n> · history <n> · message <n>` and writes the three `pool_bytes` measures into its `report.json`
- [ ] `tools/longrun loadtest` (steps 1, 10, 50, 100 and rows 3 to 5) writes `pool_bytes` for each pool once per collect process, and `sh tests/acceptance/v0.2-loadtest.sh` judges them with the lines of #owner-loadtest-idle-pools
