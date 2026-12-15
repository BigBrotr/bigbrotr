Title: History asks the window of each live recovery again, so the part of a gap above the relay's cut gets a session that covers it
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect
Depends on: #1415, #1438, store-recovery-windows, replay-page-cap

**Goal.** The plan of the scheduler asks each second of the asked window of every closed live recovery until a closed history session holds it (`docs/spec/collect.md#recovery-windows`), and `relays.history_done` follows.

**Context.** Real relays end the answer of a recovery at 100 to 1,000 events, newest first; on 10 of 68 inside the 120 s margin alone (`DECISIONS.md`, the live gap row). #1415 makes `plan::left` the one function of the plan and of the count; #1438 runs it every 30 s with the covered windows.

**Design.** `plan::Relay` gets `recovered: Vec<Window>`. `left` takes the newest stretch, not covered, of `region` and of each `recovered` window clipped to `since`, to the highest stop top of #1415 and to the depth limit, below the clock; it is a stretch like any other (one month, an open window). The role fills `recovered` from #store-recovery-windows at each step and adds the window of each recovery `SessionEnd` before its ack, as #1438 does with covered windows. A history session on it that ends refused is a stop of #1415. Out of scope: class `live`, the revisits (v0.3).

**Acceptance**
- [ ] `plan::recovery_window_asked`: a proptest, 1,000 steps with a moving clock, a relay with random recovery windows above, across and below its history top and its stops: each second of each window at or above `since` and above the highest stop gets a `History` until a covered window holds it, none after, none outside; `left` is none exactly when no such second is left
- [ ] `scheduler::gap_above_page_asked_again`: through the collect role, a `paged` and a `nip77` replay relay with `PageCap` 500 and 2,000 events in a live gap: each recovery gets 500; then a history session of the relay's class covers the recovery window `ok` (`sessions FINAL`), and `sightings` hold each of the 2,000 ids on that relay (the replay served log)
- [ ] `scheduler::recovery_window_after_restart`: race: `kill -9` after the recovery's final row is acked and before its window is asked: after the restart the window is asked and covered; two overlapping recoveries of one relay: no second is asked again after a covered window holds it (replay request log)
- [ ] `scheduler::recovery_window_hostile`: hostile: `PageCap` 100, below the relay's `page` of 500: the recovery gets 100, the walk covers the window with every id; restricted: 100 kind 1059 events in the gap each get a sighting, and no spot check asks one of them
