Title: collect counts its requests, its refusals by answer and its refused upgrades after a success in the status row of each relay and day
Type: Feature
Labels: critical
Milestone: v0.3
Lane: collect
Depends on: #586, v03-net-request-reports, v03-store-request-counts

Replaces: #1764

**Goal.** Each relay status row counts, per UTC day, collect's requests, its refusals by answer and its upgrades refused in the 24 h after a success.

**Context.** The collect part of #1764 (owner decision 2026-12-18, `DECISIONS.md`), split by lane: the reports come from #v03-net-request-reports, the doors from #v03-store-request-counts. Spec: `docs/spec/data.md#postgresql`, `docs/spec/collect.md#limits`. `spot_checks_day` is #586's. The three notes of the plan review comment on #1764 (2026-12-19) hold for box 3.

**Design.** One count statement per event. A new actor takes its success time from its row (`outcome_at` when `answered`, `live_event_at`), read in `Rows::start` before any dial and before the first tick clears them. Admission passes both reports to one count task on a bounded channel: full, it drops the count (logged at most once a minute); a clean stop drains it. Not here: `conns_day` (#645); census and CLI counts (#657, #656).

**Acceptance**
- [ ] `counts::requests_match_replay`: a replay run (live, REQ walk, NEG, fetch), then a clean stop: each relay's `requests_day` by SQL equals its replay relay's `Counters::requests`
- [ ] `counts::refusals_by_answer` (hostile): replay relays refuse upgrades (429, 403, 503 with `Retry-After`) and, on an answered socket, requests (`CLOSED rate-limited:`, a refused-class `NOTICE`): `refusals_day` holds each answer with the relay's `Counters` count; `refused_after_success` stays 0 for the `CLOSED` and `NOTICE` refusals
- [ ] `counts::after_success_across_restart` (injected clock): relays A and B answer their last upgrade at 08:00 UTC; A sends live `EVENT`s until 16:00, B none; then A, and from 17:00 B, close their sockets and refuse every upgrade with 429. With and without a collect restart at 17:00, `refused_after_success` of each day counts (`Counters::upgrades`) A's refusals before 16:00 the next day and B's before 08:00, with one of A's in between; one later refusal of each is not counted
- [ ] `counts::second_writer_at_midnight` (race): collect and a second client count on the same rows; once the rows hold collect's day-D count (`Counters::requests`), the clock passes midnight: each row holds collect's D+1 count (`Counters::requests` after midnight) plus the client's; the client's day-D count sent after the first D+1 count goes to D+1
- [ ] `counts::postgres_lost` (restricted): `pg_terminate_backend` of collect's coordination connection during the box 1 run: epochs are acknowledged after it, `requests_day` is at most `Counters::requests`, one log line gives the lost counts

