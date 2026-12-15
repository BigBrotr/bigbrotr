Title: History asks the window of each live recovery again, so the part of a gap above the relay's cut gets a session that covers it
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect
Depends on: #1415, #1438, store-recovery-windows, replay-page-cap

**Goal.** The plan asks each second of the asked window of every closed live recovery until a closed history session holds it (`docs/spec/collect.md#recovery-windows`).

**Context.** The top of `plan::region`: `cursor.pos`, else the lowest refused top (#1415), else the clock.

**Design.** `plan::Relay` gets `recovered: Vec<Window>`. `plan::left` (#1415) takes the newest uncovered stretch of `region` and of each `recovered` window clipped to `since`, the highest stop top, the depth limit and the clock. The role (#1438) fills it from #store-recovery-windows at each step and from each recovery `SessionEnd` before its ack. A session moves the history cursor, to its `t_from`, only when its written window is not empty and starts below the top of `region`; else no move, also with no cursor (`collect.md#recovery-windows`). Out of scope: class `live`, revisits.

**Acceptance**
- [ ] `plan::recovery_window_asked`: proptest, 1,000 steps, moving clock, random recovery windows above, across and below the history top and the stops: each second of each window at or above `since` and above the highest stop gets a `History` until covered, none after, none outside; `left` is none exactly when none is left
- [ ] `scheduler::gap_above_page_asked_again`: through the role, a `paged` and a `nip77` replay relay, `PageCap` 500, 2,000 events in a live gap: each recovery gets 500; a history session of the relay's class covers its window `ok` (`sessions FINAL`), `sightings` hold each of the 2,000 ids on that relay (the replay served log), and no history `req` row has `t_to` above its `started` second (SQL)
- [ ] `scheduler::recovery_window_after_restart`: race: `kill -9` after the recovery's final row is acked, before its window is asked: after the restart it is asked and covered; two overlapping recoveries: no second asked again once covered (request log)
- [ ] `scheduler::recovery_window_keeps_cursor`: through the role, two recoveries one simulated day apart. `paged`: the history `cursor.pos` (SQL) is unchanged by each recovery-window session. Restricted: `RefuseOld` refuses the first history session: `pos` is NULL after it, after an `ok` recovery-window session, a restart and a move of `probed_at`. Both: no `REQ` with `until` in the request log asks a second above the first history top and outside the recovery windows
- [ ] `scheduler::recovery_window_hostile`: hostile: `PageCap` 100 below a `page` of 500: the recovery gets 100, the walk covers the window, every id; restricted: 100 kind 1059 events in the gap each get a sighting, and no spot check asks one of them
