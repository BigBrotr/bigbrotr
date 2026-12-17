Title: Each net actor gives collect a status snapshot of its relay, with the values of the relay status row that only the actor knows
Type: Task
Labels: critical
Milestone: v0.2
Lane: net

**Goal.** `Handle::status()` returns the newest `net::actor::Status` of the relay, so the 10 s tick of collect writes the `relay_status` columns that live only in the RAM of the actor.

**Context.** Spec conflict line 2 of PR #1536 (#1388, the 10 s tick) and the finding of #1388 on #606: `Handle` has no accessor for these values. Spec: `docs/spec/flow.md#status` (the per-relay row), `docs/spec/data.md#postgresql` (`relay_status`: `socket`, `outcome`, `outcome_reason`, `outcome_at`, `failed_run`, `attempts`, `next_attempt`, `last_error`, `live_rate`, `live_event_at`, `bucket`, `read_pause_ms`, `credit_bytes`, `served_today`, `silence_closes`, `broad_filters_refused`), `docs/spec/collect.md#backoff` (the socket states). Code: `Handle`, `Actor` and `Ctx` in `crates/net/src/actor.rs`, `History` in `crates/net/src/actor/history.rs`, `Bucket` in `crates/net/src/live.rs`.

**Design.** Each actor keeps one `watch::Sender<Status>` and changes it in place where the value changes (`send_modify`); `status()` clones the value, so a read costs no message and holds no lock past the clone. `Status` holds the values above in net types (no `pg` type: collect maps them to `relay_status::Tick`). `served_today` and the day counters start again at 0 at the UTC day change. `refused` is the socket state while the host pause of `addr::Table` runs. Out of scope: the columns that collect knows (cold bytes, `pinned`, wanted, invalid shares, `sole_source`) and the upsert (#collect-flow-leftovers).

**Acceptance**
- [ ] `status::follows_replay`: replay relays, one per case: a relay that answers (`connected`, `outcome` answered, `live_event_at` of its last event); one whose name does not resolve (`backoff`, `attempts` and `next_attempt` as `core::retry` gives them, `failed_run` 3 after 3 failures); one that answers `rate-limited:` (`refused` until the pause ends); one that stays silent on a history request (`silence_closes` 1). Each value equals the one that the replay request log or `core::retry` gives, the oracles
- [ ] `status::bytes_and_credit`: `served_today` equals the bytes that the replay log shows sent on the history socket that UTC day, and `credit_bytes` equals the history permits that the actor holds, read from the pool, at 3 points of a walk, and 0 after the session
- [ ] Hostile: a relay that floods live above the token bucket: `bucket` stays within the bucket bounds and `read_pause_ms` grows by what `bb_net_read_pause_seconds_total` grows; `status()` returns a copy, never a borrow, so a caller that keeps one while the actor reads 1,000 more copies blocks nothing
- [ ] Restricted: after `stop` and `join` the last snapshot still reads, with `socket` as the actor left it; a snapshot never holds a byte of relay text (`last_error` is a reason name of `docs/spec/census.md#check-result`)
