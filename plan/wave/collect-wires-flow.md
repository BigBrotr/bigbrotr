Title: collect runs the byte pools under the governor credit and state, caps history at bandwidth and upserts the relay status rows
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect
Depends on: #508, #587, #588, #578, #589, #549, #590

Replaces: #591

**Goal.** `collect::run` builds the three pools from the collect share, runs the governor task and applies its credit and live state to the actors, caps history at `bandwidth`, shares host pauses through `relay_status`, and upserts each changed relay status row at the 10 s tick.

**Context.** #591 less its first box, now #collect-pool-gauges: no crate registers its gauges yet. `docs/spec/flow.md#permits` (the live pool, the history cap, the message pool and the cold buffers, each sized there; the credit starts at 0 at every start), `docs/spec/flow.md#path`, `docs/spec/flow.md#governor` (`live`: `reading`, `sole_closed`, `closed`; "Bandwidth"), `docs/spec/collect.md#limits` (the per-address table, the request ceiling, the halving after a refusal), `docs/spec/collect.md#backoff` (the pause in every row of the host, read before every connection and request), `docs/spec/flow.md#status` (the per-relay status row and its columns). The sizes come from `Derived` (#549).

**Design.** `collect/flow.rs`: `Pools::from(&Derived)`; `tokio::spawn(governor::run(store, pool.credit()))`; a watch channel carries `State.live` to the actors (`sole_closed` closes the relays whose `sole_source` share is above the `SoleSourceHigh` value). A token budget of `bandwidth` bytes per second gates each history request before it goes out. On `Report::Refused`, one statement writes `refused_until` and `refused_wait` into every row of the host. It reads the cold bytes per relay from the writer (#590), holds that relay's reads at 32 MB, and gives no new history permit while the total is at its quota, until it is below 3/4 (`docs/spec/flow.md#cold-quota`). A 10 s tick upserts only changed rows: socket state, outcome, counters, bucket, read pauses, credit in flight, served today, cold bytes, `pinned`, wanted, invalid shares, `sole_source`. Out of scope: the permit gauges (#collect-pool-gauges); live first under memory and the monthly transfer (v0.3).

**Acceptance**
- [ ] `live::guard_closes_subscriptions`: at the history guard only the relays above the sole-source value get `CLOSE`; at the collection guard all do; no live socket is held unread; on resume every gap is asked as `req`
- [ ] `flow::bandwidth_caps_history`: history from 20 replay relays stays at or under `bandwidth = "2MB/s"` over 5 min of measured socket bytes, and live is not cut
- [ ] `flow::host_pause_shared`: a refusal from one relay of a replay host writes `refused_until` into the rows of all its relays, and no relay of that host sends a request before it
- [ ] `chain::cold_total_holds_history` as `docs/spec/flow.md#epoch` states it
- [ ] Part of `docs/EXIT.md#v0.2` rows 1 and 2: load test rows 3 and 4 of `docs/EXIT.md#load-test` pass with these pools
