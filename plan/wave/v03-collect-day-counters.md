Title: The relay status rows count collect's requests, refusals by answer and spot checks of each relay and day
Type: Task
Labels: critical
Milestone: v0.3
Lane: net, store, collect
Depends on: #586

**Goal.** For its UTC day, each relay status row holds collect's requests to the relay, its refusals by answer, the upgrades refused after an answered connection in the 24 h before, and the spot checks by kind and result.

**Context.** Owner decision 2026-12-18 (`DECISIONS.md`, the day counters row). On `dev` ab92453 no code outside `crates/store` calls a count statement: the columns stay 0. Columns and day rule: `docs/spec/data.md#postgresql`; what counts: `docs/spec/collect.md#limits` ("The refusal measure"), `docs/spec/collect.md#spot-checks` (the labels of `bb_bigbrotr_spot_checks_total`). Tested statements: `relay_status::count_request`, `count_refusal` (`crates/store/src/pg/rows/relay_status.rs`); `Coordination` has only `count_connection`. Every request leaves an actor through `actor::request` (`crates/net/src/actor.rs`); each refusal is a `Report::Refused`. Readers: #637, #558 (`RefusedHigh`).

**Design.** One count per event through these statements, unchanged. net: `actor::request` reports each request with its time; `Report::Refused` gets `after_success`. store: `Coordination::count_request` and `count_refusal`, as `count_connection` (not sent again after a connection that ended unanswered: nothing counts twice). collect: admission passes both reports to one count task on a bounded channel; a full channel drops the count, and the task logs lost counts at most once a minute, so a slow PostgreSQL never holds admission or the tick; a clean stop drains it. The tick writes `spot_checks_day` (only collect writes it). Out of scope: `conns_day` (the budget statement of #645); the census and CLI counts (finding lines on #657, #656).

**Acceptance**
- [ ] `counts::requests_match_replay`: a replay run with a live subscription, a REQ walk, a NEG session, a body fetch, then a clean stop: `requests_day` of each relay by SQL equals `Counters::requests` of its replay relay (`crates/replay/src/lib.rs`)
- [ ] `counts::refusals_by_answer` (hostile): replay relays refuse upgrades with 429, 403, 503 with `Retry-After`, and requests with `CLOSED rate-limited:` or a refused-class `NOTICE`: `refusals_day` holds each answer with the count from the relay's `Counters`; `refused_after_success` counts only upgrades refused after an answer in the 24 h before (injected clock)
- [ ] `counts::second_writer_at_midnight` (race): a second client counts on the same rows while the injected clock crosses a UTC midnight: each row holds both writers' sum for the new day
- [ ] `counts::postgres_lost` (restricted, fault injection): `pg_terminate_backend` of collect's coordination connection during the box 1 run: epochs are acknowledged after it, `requests_day` is at most `Counters::requests`, one log line gives the lost counts
- [ ] `counts::spot_checks_day`: a relay hides 1 of 20 `have` ids: `spot_checks_day` by SQL equals, by kind and result, the growth of `bb_bigbrotr_spot_checks_total` over that session
