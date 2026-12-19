Title: The relay status rows count collect's requests and refusals by answer of each relay and day
Type: Task
Labels: critical
Milestone: v0.3
Lane: net, store, collect
Depends on: #586

**Goal.** Each relay status row holds, for its UTC day, collect's requests to the relay, its refusals by answer, and its upgrades refused after an answer in the 24 h before.

**Context.** Owner decision 2026-12-18 (`DECISIONS.md`); on `dev` ab92453 only `crates/store` calls a count statement. Columns: `docs/spec/data.md#postgresql`; what counts: `docs/spec/collect.md#limits`. Tested statements: `relay_status::count_request`, `count_refusal`; `Coordination` has only `count_connection`. Every request leaves an actor through `actor::request`. `spot_checks_day` is #586's. Readers: #637, #558.

**Design.** One count per event, through these statements. net: `actor::request` reports each request with its time; `Report::Refused` gets `after_success`, from the actor's last answered connection. A new actor takes that time from its relay status row, the newest of `outcome_at` (outcome `answered`) and `live_event_at`, which `Rows::start` reads before any dial and before the first tick clears `outcome`; a success that a later failure hid is lost: the count can be low, never high. store: `Coordination::count_request` and `count_refusal`, as `count_connection` (never sent twice). collect: admission passes both reports to one count task on a bounded channel; a full channel drops the count (logged at most once a minute), so a slow PostgreSQL holds nothing; a clean stop drains it. Out of scope: `conns_day` (#645); the census and CLI counts (finding lines on #657, #656).

**Acceptance**
- [ ] `counts::requests_match_replay`: a replay run (live, REQ walk, NEG, body fetch), then a clean stop: `requests_day` of each relay by SQL equals `Counters::requests` of its replay relay
- [ ] `counts::refusals_by_answer` (hostile): replay relays refuse upgrades with 429, 403, 503 with `Retry-After`, and requests with `CLOSED rate-limited:` or a refused-class `NOTICE`: `refusals_day` holds each answer with the count from the relay's `Counters`
- [ ] `counts::after_success_across_restart` (injected clock): a relay answers at 09:00 UTC, collect restarts at 10:00, then the relay refuses every upgrade: each refusal before 09:00 the next day counts in `refused_after_success` of its day (by `Counters::upgrades`), none after
- [ ] `counts::second_writer_at_midnight` (race): collect and a second client count on the same rows; once collect's day-D counts are in the rows by SQL, the clock passes midnight: each row holds the sum of both writers' D+1 counts, and a day-D count sent after the first D+1 count is added to D+1 (the day rule of `relay_status::count`)
- [ ] `counts::postgres_lost` (restricted, fault injection): `pg_terminate_backend` of collect's coordination connection during the box 1 run: epochs are acknowledged after it, `requests_day` is at most `Counters::requests`, one log line gives the lost counts
