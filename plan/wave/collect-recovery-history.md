Title: History asks the window of each live recovery again, so the part of a gap above the relay's cut gets a session that covers it
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect
Depends on: #1415, #1438, store-recovery-windows, replay-page-cap

**Goal.** The plan asks each second of the asked window of every closed live recovery until a closed history session holds it (`docs/spec/collect.md#recovery-windows`).

**Context.** Real relays cut a recovery's answer at 100 to 1,000 events, newest first (`DECISIONS.md`, the live gap row). #1415 makes `plan::left` the one function of plan and count; #1438 runs it with the covered windows. `plan::region` takes `cursor.pos` as its top.

**Design.** `plan::Relay` gets `recovered: Vec<Window>`. `left` takes the newest uncovered stretch of `region` and of each `recovered` window clipped to `since`, the highest stop top, the depth limit and the clock; a stretch like any other. The role fills it from #store-recovery-windows at each step and from each recovery `SessionEnd` before its ack. A session on a recovery window leaves `cursor.pos` of the history stream where it is: the move is `min(pos, t_from)` (`collect.md#recovery-windows`). Out of scope: class `live`, revisits.

**Acceptance**
- [ ] `plan::recovery_window_asked`: proptest, 1,000 steps, moving clock, random recovery windows above, across and below the history top and the stops: each second at or above `since` and above the highest stop gets a `History` until covered, none after, none outside; `left` is none exactly when none is left
- [ ] `scheduler::gap_above_page_asked_again`: through the role, a `paged` and a `nip77` replay relay with `PageCap` 500 and 2,000 events in a live gap: each recovery gets 500; a history session covers its window `ok` (`sessions FINAL`), `sightings` hold each of the 2,000 ids on that relay (the replay served log), and no history `req` row has `t_to` above its `started` second (SQL)
- [ ] `scheduler::recovery_window_after_restart`: race: `kill -9` after the recovery's final row is acked, before its window is asked: after the restart it is asked and covered; two overlapping recoveries: no second asked again once covered (request log)
- [ ] `scheduler::recovery_window_keeps_cursor`: a `paged` relay, two recoveries one simulated day apart, through the role: `cursor.pos` of the history stream (SQL) is the same before and after each recovery-window session, and the replay request log holds no `REQ` with `until` between the top of the first history session and the recovery window's `since`
- [ ] `scheduler::recovery_window_hostile`: hostile: `PageCap` 100 below a `page` of 500: the recovery gets 100, the walk covers the window, every id; restricted: 100 kind 1059 events in the gap each get a sighting, and no spot check asks one of them
