Title: The census alone moves state and health: it judges each round from the rows of its slice and writes each change on the session of its lock
Type: Feature
Milestone: v0.3
Lane: census
Depends on: v03-census-checks, #629, #632, #640, v03-store-census-reads, v03-store-census-writes, v03-store-census-log-copies

Replaces: #641

**Goal.** At the end of each round the census judges each relay with evidence in the slice through `core::relay_state`, writes `relay.state`, `relay.health` and one `relay_state_log` row per change of state, health or round outcome.

**Context.** #641 with its store doors named, and its finding of 2026-12-15: the caller closes three sequences of the census writer (epochs sent out of order, an epoch dropped while its tokens are used, `Round::open` twice). `docs/spec/census.md`: `#health-evidence`, `#life-cycle`, `#registry-writes`; `docs/spec/data.md#relays`. Parts: #629, #632 (`LimitConn`), #639, #640. Gate tests of `docs/EXIT.md#v0.3` row 9.

**Design.** `cycle::judge(slice, census_rows, collect_rows, live_rows, carried_run) -> Vec<Change>` is pure, in `at` order. A round stored `unknown` judges nothing, discards its collect rows and ends the run. Rows: `Store::census_rows`, `Store::rounds`; at a start each `core::relay_state::Relay` comes from `Store::state_log_heads` and the rows since. Each round end waits for the acknowledgement of the last copy, never skips it, then: `CensusLock::judge`, `relay_latest` through the census writer, `CensusLock::copy_missing`, then the `rounds` row; after `Stale` the census reads that relay again. Out of scope: the canary and the mass-failure guard (#v03-census-canary); `refused_since`, the words, the 403 rule and `refused-30d` (#v03-census-refusals); aliases (v0.4, v0.5).

**Acceptance**
- [ ] `cycle::one_executor`, `cycle::health_needs_answer`, `cycle::block_wins` (a block during a round: no change of that relay written, no check after) and `cycle::epoch_tokens` (the three sequences fail to compile or are refused)
- [ ] `cycle::live_socket_limits`: replay mode `LimitConn`, 30 simulated days: every census round of both relays is `limited`, health stays `up`, collect keeps both sockets, `relay_state_log` holds `limited`; after the process stops behind its proxy: failed rounds 7 days after the last answer, `down`, `dormant`
- [ ] `cycle::refusing_live_answers`: HTTP 429 on every new connection while collect's live socket receives: every round `limited`, still `active` and `up` after 30 simulated days, collect still reads it
- [ ] `cycle::collect_rows_by_time`: collect rows of a dying relay make it `flaky`, then `down`; 9 failed collect rows inside rounds stored as `unknown` give no failed round
- [ ] `cycle::state_log_outcomes`: `relay_state_log` equals what `core::relay_state` computes again from `checks` (both writers, `live` rows included) and `rounds`, also with a census restart in the middle; per relay and day the five outcome intervals, cut by the `rounds` slices, add up to the judged time
- [ ] Part of `docs/EXIT.md#v0.3` row 11: no health change from an unknown or refused round; `relay_state_log` equals the state computed again from the `checks` rows
