Title: Coordination::count_request and count_refusal write one request and one refusal by its answer into the relay's status row of the day
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store

Replaces: #1764

**Goal.** `Coordination::count_request` and `Coordination::count_refusal` count one request, and one refusal by its answer, of a relay in its status row of the day, so collect and the census can count them (`docs/spec/collect.md#limits`, the refusal measure).

**Context.** The store part of #1764, split by lane: #v03-net-request-reports gives the reports, #v03-collect-request-counts counts them. Spec: `docs/spec/data.md#postgresql` (the day counters), `docs/spec/collect.md#limits`. The statements exist and are tested in lane `store-schema`: `relay_status::count_request` and `count_refusal` (`crates/store/src/pg/rows/relay_status.rs`). `Coordination::count_connection` (`crates/store/src/coordination.rs`) is the model, and `pg::no_second_count` its fault test. The census counts its checks through the same doors (finding of plan PR #1733 on #657).

**Design.** `Coordination::count_request(relay, at)` and `Coordination::count_refusal(relay, at, answer, after_success)`, as `count_connection`: one statement each, run with `Again::Unless`, so a count whose connection ended with no answer is not sent again (it can have counted), and its error is the answer. Out of scope: the callers (#v03-collect-request-counts, the census #657), `spot_checks_day` (#586), `conns_day` (#645).

**Acceptance**
- [ ] `coordination::request_and_refusal_counts`: on two relays of one host, 3 `count_request` and one `count_refusal` of each answer (429, 403, 503 with `Retry-After`, `rate-limited`, a refused-class `NOTICE`), two of them with `after_success`: `requests_day`, `refusals_day` and `refused_after_success` of each row, read by the test's own SQL, equal the calls that the test made, and `Coordination::host` gives their sums
- [ ] `pg::no_second_count` (fault injection) covers both doors: a count whose answer is lost after PostgreSQL committed it returns its error, and the row holds it once
- [ ] `coordination::count_takes_its_time`: a request counted at 23:59:59.999 UTC, one at 00:00:00.000 of the next day, then one more of the first day: the row holds the new day with 2 requests (`docs/spec/data.md#postgresql`, day counters, and the rule of #v03-collect-request-counts box 4: a day-D count sent after the first D+1 count goes to D+1)
