Title: The byte pools keep their permit gauges equal to their bytes in use and their size, and /metrics serves them
Type: Task
Labels: critical
Milestone: v0.2
Lane: core, app
Depends on: #1283, #1285

**Goal.** `core::metrics::register` registers `bb_core_permits_bytes{pool}` and `bb_core_permits_capacity_bytes{pool}` (`docs/spec/flow.md#metrics`, row "permits"), a pool built with that handle keeps both equal to its own counts at every change, and `metrics::registry` registers them, so a scrape of `/metrics` shows how full each pool is.

**Context.** Split from #1030, whose one box needed three lanes: the gauges, `/metrics` of collect and the load test harness. `core::permit::Pool` (#572) counts `used` and `size` per pool under one `Mutex`. #1283 adds `prometheus-client` to core (no I/O: `layers::core_does_no_io` holds). The registry and its `Handles` are in `crates/bigbrotr/src/metrics/mod.rs`; #1285 passes the handles to the role. Name rule and reference: `docs/spec/code.md#metrics`. The label values are the fixed words `live`, `history`, `message`; no relay label.

**Design.** `crates/core/src/metrics.rs`: `PermitMetrics` (two `Family<PoolLabel, Gauge>`) and `register(&mut Registry) -> PermitMetrics`, prefix `bb_core`. A pool built with a handle sets the series of a pool under its lock at each change of `used` (take, shrink, grow, split, drop) and sets the capacity once, so a scrape never reads a count that the pool did not hold. `Pool::new` keeps its signature (a pool with no handle), so no file of another lane changes. Capacity is the size; for history, the cap (the credit has `bb_store_governor_credit_ratio`). `Handles` gets `core: PermitMetrics`, and `reference_registry` lists both families. Out of scope: collect builds its pools with the handle (#collect-pool-gauges); the load test reads them (#loadtest-reads-idle-pools).

**Acceptance**
- [ ] `permit::gauges_follow_the_pools` (proptest, 256 cases of random take, shrink, grow, split, drop, credit changes and takes larger than a pool, over the three pools): after each step the text of the registry has `bb_core_permits_bytes{pool="<p>"}` equal to the bytes of the permits that the test holds of that pool (its own ledger), and the capacity equal to the size given to the constructor; after the last drop each pool reads 0
- [ ] `permit::gauges_under_concurrent_drops`: 8 threads take, split and drop permits of one pool at once; no scrape during the run reads above the size or below 0, and at the end each gauge equals `Pool::in_use`, which is 0
- [ ] `metrics::permit_gauges_served`: a pool built with the `core` handle of `registry()`, after a live take of 1,000 bytes, makes a scrape of `/metrics` show `bb_core_permits_bytes{pool="live"} 1000` and the capacity of each pool; after the drop it shows 0
- [ ] `bigbrotr schema metrics` lists `bb_core_permits_bytes` and `bb_core_permits_capacity_bytes` once each as gauges (`metrics::schema_metrics`), and the row checks of `docs/spec/code.md#metrics` pass
