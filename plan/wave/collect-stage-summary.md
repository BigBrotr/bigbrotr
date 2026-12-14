Title: collect gives the governor its stage summary at each 10 s tick, so status reads its relays, ingest, lag, memory and stages
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect
Depends on: #591, store-status-rows, app-status-collect

**Goal.** At each 10 s tick collect sends `status::stages::Collect` on the `collect` channel of the governor, so the `governor` row holds every number of collect that `bigbrotr status` prints.

**Context.** `docs/spec/flow.md#status` (the parts of `stages`; the `--stages` example), `docs/spec/cli.md#status` (new and copies: 1-minute averages; copies resolved in RAM and repeated bodies: since collect started; live p95: from receipt to the acknowledged write), `docs/spec/collect.md#dedupe-map` (a live copy treated as new at a full fallback queue is the only source of repeated bodies), `docs/spec/flow.md#cold-quota` (the cold bytes on the writer's `watch`). The channel and `Ack.locators_ms`: #store-status-rows; the type: #app-status-collect; the tick and the governor task: #591. `docs/EXIT.md#v0.2` row 4 reads the two shares from `status`.

**Design.** `collect/stages.rs`: one `Tally` that admission, the dedupe map, the actors and the chain acks feed, and the tick turns into `Collect`: `at_ms` (the time of the tick); `since_ms`; the relay counts of the socket states of the tick; `ingest` (new events and copies per second over the last minute; dedupe hits over the copies of known ids, and repeated bodies over the bodies written, since the start); `lag` (`admit_s`, `derived_s` from `locators_ms`, `live_p95_s` from receipt to the ack of its epoch; each a p95 of the last minute); `memory` (cgroup `memory.current` and `memory.max`; no limit there: the collect share of `Derived`); the history line; the stage entries, with the values of the bottleneck rule (`flow.md#status`). Out of scope: the `Idle:` part (#later-stages-idle); refusal counts by the rule of `census.md#refusals` (v0.3, #643).

**Acceptance**
- [ ] `stages::copies_against_replay`: 20 replay relays, a map that holds every id: `dedupe_hit_ratio` is 1.0 and the copies of the tally equal the copies replay served (truth: replay's served lists)
- [ ] `stages::repeated_bodies_by_sql`: merges stopped and the fallback queue held full under live copies: `repeated_bodies_ratio` × bodies written equals `count() - uniqExact(id)` of `events` by SQL
- [ ] `stages::relay_counts_from_rows`: the relay counts equal, per socket state, the `relay_status` rows of the same tick by SQL
- [ ] `stages::lag_p95`: a `Tally` fed 100 known receipt and ack times gives the nearest-rank p95 of the sorted list
- [ ] `stages::in_the_row`: after a replay run, `stages.collect` of the `governor` row by SQL parses as `Collect`, with `since_ms` the start and `at_ms` at most 10 s old; after collect stops and a job's governor tick writes the row, `at_ms` is unchanged
