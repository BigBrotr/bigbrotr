Title: History asks a relay nothing at or below a refused window until its next probe, and one function gives the plan its window and status its count
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect
Depends on: #584, replay-refuses-old-reads

**Goal.** After a refused history session the scheduler does what `docs/spec/collect.md#history-asks` says, and one function gives the plan a relay's next window and says when the relay is done.

**Context.** `plan::region` (#575) bounds a relay by `since`, the depth limit and the cursor, or the clock when it has none. A `refused_auth`, `refused_age` or `refused_size` session covers nothing, so `next` gives the same window, or a new sliver above it, at each 30 s step: about 2,880 refused requests a day, while `relays.history_done` counts the relay done.

**Design.**
- `plan::Relay` gets the broad-filters flag and `refused`: top (`t_to`) and status of each closed history session that ended `refused_age`, or `refused_auth` or `refused_size` with a start at or after `relay_status.probed_at`.
- `plan::left(&Relay, &Inputs) -> Option<Window>`: `newest_gap` of `region`. A stop is `refused_age`, `refused_auth`, or `refused_size` on a flagged relay: the bottom of `region` is also the highest stop top. With no cursor, its top is the lowest refused top. `next` takes each window from `left`, the only caller of `region`. A relay with no `left` is done: #collect-stage-summary counts by it.
- Without the flag, a window whose top is a `refused_size` top goes out as `Paged`.
- The scheduler (#584) fills `refused` from `sessions` at its start and from each `SessionEnd` as it arrives, before its epoch is acknowledged.

Out of scope: `auth = "on"` (#later-auth-on-history-stop).

**Acceptance**
- [ ] `plan::refused_windows_stop`: property, 1,000 simulated steps with a moving clock, a relay that refuses each window at or below a point, per stop: no `History` at or below the refused top while `probed_at` stays, none above it with no cursor; when `probed_at` moves, `refused_auth` and `refused_size` get that window once more, `refused_age` never. A refused top above the clock, below `since` or twice keeps the rules of `check_step`. At every step a relay with no `left` gets no `History`
- [ ] `scheduler::refused_window_asked_once`: `since = "all"`, a `paged` replay relay with events in two months, `RefuseOld` at the start of the newer. From its `CLOSED` on, over 20 plan steps and a restart: `Counters::reqs` holds no new `REQ` with `until` below that start; `sessions` by SQL holds one `refused_auth` row. After `probed_at` moves by SQL: one more of each
- [ ] `scheduler::refused_size_window_goes_to_req`: a `nip77` replay relay with `max_sync` 0: `sessions` by SQL holds, per month with events, one `neg` row `refused_size`, then `req` rows that cover it `ok`
