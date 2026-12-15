Title: collect runs the history plan: probes, sessions with ids, wanted bodies, final rows, cursor moves and registry changes
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect
Depends on: #591, net-fetch-end-pieces, store-scheduler-doors, collect-scheduler-rules, collect-history-ladder

Replaces: #584

**Goal.** The role runs the history plan of `collect::scheduler`.

**Context.** #584 less #app-relay-sync, #app-relay-probe-writes. Spec: `docs/spec/collect.md#scheduler`, `#sessions`, `#nip77`, `#backoff`, `#relays`, `#class`. Not here: the refused-window floor (PR #1358), spot checks (#586).

**Design.** Every 30 s one task reads the registry, `relay_status` and the coverage and runs `plan::next`; each `Assign::History` becomes `Handle::history`. collect holds each `SessionEnd`: the final row, then the cursor move after its epoch ack; the plan reads its written window as covered before the ack. Wanted ids go to `Handle::fetch` by `scheduler::fetch`: a NEG session that an `unsent` id ends writes `t_from = t_to`, `refused` or `interrupted` by `Fetched.refused`; its `wanted` rows keep their counts, as after a crash. A relay whose host pause runs (`#scheduler`, rule 4), or whose wait of `scheduler::ladder` runs, is not in the plan's relays, so its window closes; the ladder gets each history `SessionEnd`.

**Acceptance**
- [ ] `scheduler::history_covers_replay`: 3 paged and 2 NIP-77 replay relays, 2 months each: the written windows of the closed sessions (`sessions FINAL`) hold every replay id; each cursor moves only after its epoch ack; with the ack held for 3 plan steps no window is asked twice (request log); `neg::local_set_own_sightings_only`
- [ ] `neg::wanted_survives_crash`: `kill -9` with open `wanted` rows; after the restart they are fetched, sightings written, rows deleted
- [ ] `scheduler::body_fetch_order`: a body the announcer does not serve (`EOSE` without it) comes from the holder with the fewest bytes served; 3 failures give `missing`, `unserved` and `interrupted`; a sole announcer that never serves is asked 3 times, then `missing` 1
- [ ] `scheduler::rate_limited_fetch_ends`: hostile: 2 replay relays, each the sole announcer of 1 id in its own history month, answer every by-id `REQ` with `CLOSED rate-limited:` (1 h). On paused time each session ends `refused` within 2 steps; none starts in a pause; both windows close and a third relay gets a third month; over 3 pauses: one by-id `REQ` per pause, each `wanted` row at `attempts` 0. `scheduler::down_relay_waits`: a `paged` relay whose name does not resolve has 2 to 16 history sessions in 2 h
- [ ] `scheduler::registry_change_interrupts`: a relay set to `blocked` loses its actor at the next read; its open sessions end `interrupted` at the last instant read
- [ ] `scheduler::probe_writes_class`: a relay with no class is probed at start (its row holds `class`, `probed_at`, `page`), and again after 3 NIP-77 errors in a row
