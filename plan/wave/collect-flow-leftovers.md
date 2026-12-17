Title: collect caps history at bandwidth, shares host pauses through relay_status, upserts the changed relay status rows at its 10 s tick, and gives the governor the chain in flight
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect
Depends on: #1388, net-history-bandwidth, net-actor-status, store-coordination-writes, store-chain-in-flight

Replaces: #591

**Goal.** The rest of #591 after #1388: collect runs history under `bandwidth`, shares host pauses through `relay_status`, keeps each status row current, and the governor reads L from the chain in flight.

**Context.** Boxes 2 and 3 of #1388 and its 10 s tick, which need net and store doors (spec answers, PR #1536). Spec: `docs/spec/flow.md#governor` ("Bandwidth", input L), `docs/spec/collect.md#backoff` (rule 1), `docs/spec/flow.md#status`, `docs/spec/data.md#postgresql` (`relay_status`). Doors: `net::Bandwidth` (#net-history-bandwidth), `Handle::status()` (#net-actor-status), `Coordination` writes and reconnection (#store-coordination-writes), `Writer::chain_running()` (#store-chain-in-flight). Code: `crates/bigbrotr/src/collect/`.

**Design.** One function builds `Shared` with the `net::Bandwidth` of the configuration; `collect::run` and the tests call it. On `Report::Refused` collect reads `Table::paused` of the relay and writes it with `pause_host`; each 10 s tick writes again the pauses in force. At start and at each tick, `Coordination::relay_statuses()` gives the pauses in force, which go into the table. The tick builds a `Tick` per relay from `Handle::status()` and collect's values (the writer's cold bytes and `pinned`, wanted rows, invalid shares, `sole_source`) and upserts the changed rows. `Governor::new` takes `Writer::chain_running()`. The `Connect` of `collect/flow.rs` goes (`Store` reconnects). Out of scope: #collect-chain-inputs; the load test rows (#1101).

**Acceptance**
- [ ] `flow::bandwidth_caps_history`: `bandwidth = "2MB/s"`; the test drives `Handle::history` of actors on that `Shared` (as `collect/neg.rs` does) on 20 replay relays beside live: from the start (budget empty), the history bytes of the replay log (the oracle) up to each instant t ≤ 300 s (test clock) stay within 2 MB/s × t plus the receive buffers of the history sockets; live is not cut
- [ ] `flow::host_pause_shared`: a refusal from one relay of a replay host writes `refused_until` into the rows of all its relays, and none of them sends a request before it; a collect started again in the pause sends that host nothing before it (replay request log); a pause taken while PostgreSQL refuses connections is in the rows at the first tick after
- [ ] `flow::status_rows_tick`: after a replay run each `relay_status` row by SQL holds the snapshot and collect's values of the last tick; a quiet tick changes no row (`at` stays); after `pg_terminate_backend` of collect's backends, the rows and the `governor` row come back at the next tick
- [ ] `flow::governor_sees_a_stalled_chain` (fault injection): a second session holds `LOCK TABLE batch` while collect writes: within 2 ticks the `governor` row shows L above 0.5 and a halved credit, which climbs again after the lock
