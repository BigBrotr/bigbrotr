Title: History asks a relay nothing at or below a refused window until its next probe, and one function gives the plan its window and status its count
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect
Depends on: #584, replay-refuses-old-reads, store-refused-sessions

**Goal.** After a refused history session the scheduler follows `docs/spec/collect.md#history-asks`, and one function gives the plan its next window and says when a relay is done.

**Context.** A `refused_auth`, `refused_age` or `refused_size` session covers nothing, so `plan::next` (#575) gives its window again at each 30 s step: about 2,880 refused requests a day.

**Design.**
- `plan::Relay` gets the broad-filters flag, `probed_at` and `refused`: the rows of #store-refused-sessions (status, top `t_to`, asked bottom, start).
- `plan::left(&Relay, &Inputs) -> Option<Window>`: `newest_gap` of `region`. It drops each `refused_auth` and `refused_size` entry that started before `probed_at`. Each other entry is a stop (`refused_size`: only on a flagged relay): the bottom of `region` is also the highest stop top. With no cursor, its top is the lowest refused top. `next` takes each window from `left`, the only caller of `region`. A relay with no `left` is done: #collect-stage-summary counts by it.
- Without the flag, a window inside the asked window of a `refused_size` entry goes out as `Paged`.
- The scheduler in the role (#584 or its replacement) reads `probed_at` at each 30 s step, and fills `refused` from #store-refused-sessions at its start and from each `SessionEnd`, before its epoch is acknowledged.

Out of scope: `auth = "on"` (#later-auth-on-history-stop).

**Acceptance**
- [ ] `plan::refused_windows_stop`: property, 1,000 steps, a moving clock, a relay that refuses each window at or below a point, per stop: no `History` at or below the refused top while `probed_at` stays, none above it with no cursor; when `probed_at` moves, `refused_auth` and `refused_size` get that window once more, `refused_age` never. A refused top above the clock, below `since` or twice keeps the rules of `check_step`. Without the flag, each window inside a `refused_size` asked window is `Paged`, also below a covered part. A relay with no `left` never gets `History`
- [ ] `scheduler::refused_window_asked_once`: `since = "all"`, a `paged` replay relay with events in two months, `RefuseOld` at the start of the newer. On paused tokio time (`start_paused`), from its `CLOSED` on, over 20 plan steps, counted by the test, and a restart: `Counters::reqs` holds no new `REQ` with `until` below that start; `sessions` by SQL holds one `refused_auth` row. After `probed_at` moves by SQL: one more of each
- [ ] `scheduler::refused_size_window_goes_to_req`: a `nip77` replay relay with `max_sync` 0: `sessions` by SQL holds, per month with events, one `neg` row `refused_size`, then `req` rows that cover it `ok`
