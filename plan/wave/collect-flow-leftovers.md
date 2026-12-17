Title: collect caps history at bandwidth, shares host pauses through relay_status, upserts the changed relay status rows at its 10 s tick, and gives the governor the chain in flight
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect
Depends on: #1388, net-history-bandwidth, net-actor-status, store-coordination-writes, store-chain-in-flight

Replaces: #591

**Goal.** The rest of #591 after #1388: collect runs history under `bandwidth`, writes and obeys host pauses through `relay_status`, keeps each relay's status row current, and the governor reads L from the chain in flight.

**Context.** Boxes 2 and 3 of #1388 and its 10 s tick, which needed net and store doors (the spec answers on PR #1536). Spec: `docs/spec/flow.md#governor` ("Bandwidth", the sole-source share, input L), `docs/spec/collect.md#backoff` (rule 1: collect's table, the rows at start and at each tick), `docs/spec/flow.md#status` (the per-relay row), `docs/spec/data.md#postgresql` (`relay_status`). Doors: `net::Bandwidth` and `bb_net_received_bytes_total` (#net-history-bandwidth), `Handle::status()` (#net-actor-status), `Coordination::pause_host`, `upsert_relay_status` and the reopened connections (#store-coordination-writes), `Writer::chain_running()` (#store-chain-in-flight). Code: `crates/bigbrotr/src/collect/flow.rs`, `collect/mod.rs`.

**Design.** `bandwidth` of the configuration builds the `net::Bandwidth` of `Shared`. On `Report::Refused` collect reads `Table::paused` of the relay and writes it with `pause_host`. At start and at each 10 s tick, `Coordination::relay_statuses()` gives the pauses in force, which go into the table. The tick builds a `Tick` per relay from `Handle::status()` and collect's own values (cold bytes and `pinned` of the writer, wanted rows, invalid shares, `sole_source` of `Shares`) and upserts the rows whose values changed. `Governor::new` takes `Writer::chain_running()`. The `Connect` of `collect/flow.rs` goes: `Store` opens its connection again. Out of scope: the cold quota end to end (#collect-chain-inputs); the load test rows (#1101).

**Acceptance**
- [ ] `flow::bandwidth_caps_history`: history from 20 replay relays stays at or under `bandwidth = "2MB/s"` over 5 min of measured socket bytes (the replay log is the oracle), and live is not cut
- [ ] `flow::host_pause_shared`: a refusal from one relay of a replay host writes `refused_until` into the rows of all its relays, and no relay of that host sends a request before it; a collect started again during the pause sends that host nothing before `refused_until` (replay request log)
- [ ] `flow::status_rows_tick`: after a replay run each `relay_status` row by SQL holds the snapshot and collect's values of the last tick; a quiet tick writes no row (`at` stays); after `pg_terminate_backend` of collect's backends the rows and the `governor` row come back at the next tick
- [ ] `flow::governor_sees_a_stalled_chain` (fault injection): a second session holds `LOCK TABLE batch` while collect writes: the `governor` row shows L above 0.5 and a halved credit within 2 ticks, and the credit climbs again after the lock ends
