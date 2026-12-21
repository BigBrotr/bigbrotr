Title: History walks once per catch-all endpoint: a path that is not the endpoint's reference walks no history
Type: Feature
Labels: critical
Milestone: v0.3
Lane: collect
Depends on: v03-census-catch-all-step, v03-store-collect-census-reads

**Goal.** A catch-all host is walked by history once, by the reference of its endpoint, not once per path under one host budget, so the history of `"discovered"` ends in weeks, not months.

**Context.** `docs/spec/collect.md#one-walk` (the rule, the limit for real paths, why) and the `DECISIONS.md` row "History walks once per catch-all endpoint": the history simulation of 2026-12-21 gives 123 to 263 days to finish with every path and 25 to 43 days with one walk per endpoint (network size, 5 MB/s). `endpoint.catch_all` comes from #v03-census-catch-all-step. The reference of an endpoint: `docs/spec/census.md#alias-test` ("The reference of an endpoint"; no alias exists in v0.3). The plan: `crates/bigbrotr/src/collect/scheduler/plan.rs` (`left`, one function for the plan and `relays.history_done`); its inputs: `crates/bigbrotr/src/collect/history.rs`.

**Design.** Beside the registry, collect reads each relay's endpoint key and row with `Store::relay_endpoints` (#v03-store-collect-census-reads). `plan::Relay` gains `walks_history`: false for a path relay whose endpoint and parent path have `catch_all = true` and that is not the reference; `left` gives such a relay no window, so it counts as done. A change of the row applies at the next plan step; an open session ends as usual. Live is not changed. Hostile, race and restricted cases: a reference that is not `active` (the oldest `active` URL of the endpoint walks), a row that turns false (every path walks again from its own cursor), a host with 28 paths (one walk). Out of scope: aliases and verdicts (v0.5).

**Acceptance**
- [ ] `plan::one_walk_per_endpoint` (pure): 28 paths of a catch-all endpoint: only the reference gets windows and the other 27 count as done; with `catch_all` NULL or false every path walks
- [ ] `history::catch_all_reference_walks` (replay `CatchAll`, real engines): after step 1, only the reference has history `sessions` rows, and each path keeps its live session
- [ ] `plan::reference_moves`: the root set `dormant` makes the oldest `active` path the reference at the next plan step, and it walks from its own cursor
