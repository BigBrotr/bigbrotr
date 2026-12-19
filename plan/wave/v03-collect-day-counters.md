Title: The relay status rows count collect's requests and refusals by answer of each relay and day
Type: Task
Labels: critical
Milestone: v0.3
Lane: net, store, collect
Depends on: #586

**Goal.** Each relay status row counts, per UTC day, collect's requests, its refusals by answer and its upgrades refused in the 24 h after a success.

**Context.** Owner decision 2026-12-18 (`DECISIONS.md`): on `dev` only `crates/store` calls a count statement. Spec: `docs/spec/data.md#postgresql`, `docs/spec/collect.md#limits`. Tested statements: `relay_status::count_request`, `count_refusal`. `spot_checks_day` is #586's.

**Design.** One count statement per event. net: `actor::request` (every request passes it) reports each with its time. One success time per relay, in RAM and from the row: the newest of its last answered connection and last live `EVENT`. A new actor takes it from its row (`outcome_at` when `answered`, `live_event_at`), read in `Rows::start` before any dial and before the first tick clears them: the count is never high. `Report::Refused` gets `after_success`: true only for an upgrade refused (`refused_dial`) at most 24 h after the success time, never for a `CLOSED` or `NOTICE` refusal. store: `Coordination::count_request` and `count_refusal`, as `count_connection` (never sent twice). collect: admission passes both reports to one count task on a bounded channel: full, it drops the count (logged at most once a minute); a clean stop drains it. Not here: `conns_day` (#645); census and CLI counts (#657, #656).

**Acceptance**
- [ ] `counts::requests_match_replay`: a replay run (live, REQ walk, NEG, fetch), then a clean stop: each relay's `requests_day` by SQL equals its replay relay's `Counters::requests`
- [ ] `counts::refusals_by_answer` (hostile): replay relays refuse upgrades (429, 403, 503 with `Retry-After`) and, on an answered socket, requests (`CLOSED rate-limited:`, a refused-class `NOTICE`): `refusals_day` holds each answer with the relay's `Counters` count; `refused_after_success` stays 0 for the `CLOSED` and `NOTICE` refusals
- [ ] `counts::after_success_across_restart` (injected clock): a relay answers at 09:00 UTC, sends a live `EVENT` at 09:40 and, once its row holds both times, refuses every upgrade: with and without a collect restart at 10:00, each refusal before 09:40 the next day counts in `refused_after_success` of its day (by `Counters::upgrades`), none after
- [ ] `counts::second_writer_at_midnight` (race): collect and a second client count on the same rows; once the rows hold collect's day-D count (`Counters::requests`), the clock passes midnight: each row holds collect's D+1 count (`Counters::requests` after midnight) plus the client's, and the client's day-D count sent after the first D+1 count goes to D+1 (`relay_status::count`)
- [ ] `counts::postgres_lost` (restricted): `pg_terminate_backend` of collect's coordination connection during the box 1 run: epochs are acknowledged after it, `requests_day` is at most `Counters::requests`, one log line gives the lost counts
