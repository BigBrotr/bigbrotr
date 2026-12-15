Title: History asks a relay nothing at or below a refused window until its next probe, and one function gives the plan its window and status its count
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect
Depends on: #584, replay-refuses-old-reads

**Goal.** The scheduler follows `docs/spec/collect.md#history-asks` after a refused session, and one function gives the plan its window and says when a relay is done.

**Context.** `plan::next` (#575) gives a refused window again at each 30 s step: 2,880 refused requests a day.

**Design.**
- `plan::Relay` gets the broad-filters flag, `probed_at` and `refused`: status, top (`t_to`) and start of each refused history session.
- `plan::left(&Relay, &Inputs) -> Option<Window>`: `newest_gap` of `region`. It drops each `refused_auth` and `refused_size` entry that started before `probed_at`, so a new probe reopens that window once, also on a flagged relay; `refused_age` never. Each other entry is a stop (`refused_size`: only on a flagged relay): the bottom of `region` is also the highest stop top. With no cursor, its top is the lowest refused top. `next` takes each window from `left`, the only caller of `region`. A relay with no `left` is done: #collect-stage-summary counts by it.
- Without the flag, a window whose top is a `refused_size` top goes out as `Paged`.
- The scheduler (#584; `collect-scheduler-runs` of plan PR #1383 replaces it) reads `probed_at` at each 30 s step. It fills `refused` at its start from the refused sessions of `store` (`store-scheduler-doors` of that PR), and from each `SessionEnd`, before its epoch is acknowledged. With no such read this issue is `blocked`.

Out of scope: `auth = "on"` (#later-auth-on-history-stop).

**Acceptance**
- [ ] `plan::refused_windows_stop`: property, 1,000 steps, a moving clock, a relay that refuses each window at or below a point, per stop: no `History` at or below the refused top while `probed_at` stays, none above it with no cursor; when `probed_at` moves, `refused_auth` and `refused_size` get that window once more, `refused_age` never. A refused top above the clock, below `since` or twice keeps the rules of `check_step`. A relay with no `left` gets no `History`
- [ ] `scheduler::refused_window_asked_once`: `since = "all"`, a `paged` replay relay with events in two months, `RefuseOld` at the start of the newer. On paused tokio time (`start_paused`), from its `CLOSED`, over 20 plan steps, which the test counts, and a restart: `Counters::reqs` holds no new `REQ` with `until` below that start; `sessions` by SQL holds one `refused_auth` row. After `probed_at` moves by SQL: one more of each
- [ ] `scheduler::refused_size_window_goes_to_req`: a `nip77` replay relay with `max_sync` 0: `sessions` by SQL holds, per month with events, one `neg` row `refused_size`, then `req` rows that cover it `ok`
