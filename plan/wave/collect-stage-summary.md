Title: collect gives the governor its stage summary at each 10 s tick, so status reads its relays, ingest, lag, memory and stages
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect
Depends on: #591, store-status-rows, app-status-collect

**Goal.** At each tick collect sends `status::stages::Collect` on the `collect` channel of the governor, so the `governor` row holds every number of collect that `bigbrotr status` prints.

**Context.** `docs/spec/flow.md#status` (`stages`, history work, each value of the bottleneck rule), `docs/spec/cli.md#status`, `docs/spec/collect.md#dedupe-map` (repeated bodies). The channel and `Ack.locators_ms`: #store-status-rows; the type and the rule: #app-status-collect; the tick, the pools and the host pause: #591. Read by `docs/EXIT.md#v0.2` row 4 and `#v0.3` row 1.

**Design.** `collect/stages.rs`: one `Tally` that the actors, the verify pool, admission, the dedupe map, the scheduler and the chain acks feed, and the tick turns into `Collect`: `at_ms`; `since_ms`; the relay counts of the socket states, `history` and `history_done` (from the scheduler's windows); `ingest`; `lag` (`admit_s`, `derived_s` from `locators_ms`, `live_p95_s` from receipt to the ack of its epoch; each a p95 of the last minute); `memory` (cgroup `memory.current` and `memory.max`; no limit there: the collect share of `Derived`); the history line; the stage entries with each value of the rule. Out of scope: the `Idle:` part (#later-stages-idle); refusal counts (v0.3, #643).

**Acceptance**
- [ ] `stages::copies_against_replay`: 20 replay relays, a map that holds every id: `dedupe_hit_ratio` is 1.0 and the copies of the tally equal the copies replay served
- [ ] `stages::repeated_bodies_by_sql`: merges stopped and the fallback queue held full under live copies: `repeated_bodies_ratio` × bodies written equals `count() - uniqExact(id)` of `events` by SQL
- [ ] `stages::relay_counts_from_rows`: the relay counts equal, per socket state, the `relay_status` rows of the same tick by SQL
- [ ] `stages::lag_p95`: a `Tally` fed 100 known receipt and ack times gives the nearest-rank p95 of the sorted list
- [ ] `stages::in_the_row`: after a replay run, `stages.collect` of the `governor` row by SQL parses as `Collect`, with `since_ms` the start and `at_ms` at most 10 s old; after collect stops and a job's governor tick writes the row, `at_ms` is unchanged
- [ ] `stages::rule_values_from_state`: replay relays with two months of history. `status --stages` says `history bandwidth` while history runs at `bandwidth`. `status --json` gives `admission` while a verify pool of 1 thread stays busy; `hosts` while one host's `rate-limited:` pause holds every due history request, with `history_done` below `history` though every relay has an `ok` session; `sockets` while every relay with work left is inside a `Slow` request. At each point and at the end, `history_done` equals the relays whose written windows cover their range, by SQL on `sessions`
