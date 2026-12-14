Title: collect builds its byte pools with the permit gauges, and every pool reads 0 on /metrics when collect is idle
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect
Depends on: collect-wires-flow, core-permit-gauges, #1286

Replaces: #591

**Goal.** `collect::run` builds its three pools with the `core` handle of the metrics registry, so `/metrics` of collect shows how full each pool is, and a gate test proves that every pool returns to 0 when collect is idle (`docs/spec/flow.md#permits`).

**Context.** The first box of #591, split from it with #1030: the gauges are #core-permit-gauges, the pools are built in #collect-wires-flow, and the role gets the handles of the registry with #1286. Idle, as `docs/spec/flow.md#idle-pools` says it: the replay `Handle` is dropped (its `Drop` aborts the listener tasks, so the listeners are gone and collect cannot reconnect and take a history permit), `bb_store_cold_bytes` is 0 (a cold row can keep its permit until it is written, `docs/spec/flow.md#cold-quota`), and a quiet minute has passed. A leaked permit never comes back, so one reading at idle sees every leak of the run. A live frame above 128 KiB takes the rest from the message pool (`docs/spec/flow.md#permits` item 5), so the test sends one: else the `message` reading is 0 by construction. The replay modes: `docs/spec/code.md#replay` (`Slow`: after 30 s of silence inside a request the permit returns to the pool).

**Design.** `Pools::from(&Derived)` takes the `core` handle (`Pool::new` stays for tests that scrape nothing). The tests scrape `/metrics` of the role, the user's entry point, and read nothing from inside the process; time is the paused tokio clock. Out of scope: the load test reading (#loadtest-reads-idle-pools).

**Acceptance**
- [ ] `flow::pools_return_to_zero_when_idle`: after a run against 20 replay relays with live and history, in which one relay sends a live event of 200 KiB (the record has it), once the replay `Handle` is dropped, `bb_store_cold_bytes` is 0 and a quiet minute has passed, a scrape of `/metrics` of collect has `bb_core_permits_bytes` 0 for `live`, `history` and `message`
- [ ] `flow::pool_gauges_show_derived_sizes`: a scrape at the start of collect has `bb_core_permits_capacity_bytes` of each pool equal to the sizes of `Derived` for the configuration of the test
- [ ] `flow::slow_relay_gives_its_permit_back`: with the replay mode `Slow` among the 20 relays, a scrape during its silence shows its bytes in the history pool, and the idle scrape of the first box reads 0
