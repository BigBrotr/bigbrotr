Title: collect runs the history plan: probes, sessions with ids, wanted bodies, final rows, cursor moves and registry changes
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect
Depends on: #591, net-fetch-end-pieces, store-scheduler-doors, collect-scheduler-rules

Replaces: #584

**Goal.** The role runs `collect::scheduler`: probes, history sessions, `wanted` bodies, final rows, cursor moves, registry changes.

**Context.** #584 less #app-relay-sync and #app-relay-probe-writes. Spec: `docs/spec/collect.md#scheduler`, `#sessions`, `#nip77`, `#backoff`, `#relays`, `#class`. Not here: the refused-window floor (plan PR #1358, later).

**Design.** Every 30 s one task reads the registry, `relay_status` and the coverage and runs `plan::next`; one window scan fills the map and local sets; each `Assign::History` becomes `Handle::history`. collect holds each `SessionEnd`: the final row, then the cursor move after its epoch ack; the plan reads its written window as covered before the ack. Wanted ids go to `Handle::fetch` by `scheduler::fetch`: a `missed` id counts one attempt; the first `unsent` id ends the NEG session `refused` with `t_from = t_to` (`#backoff`, rule 3). Its `wanted` rows keep their counts for the next session, as after a crash. A relay whose host pause runs is not in the plan's relays (`#scheduler`, rule 4), so its window closes. Not here: spot checks (#586).

**Acceptance**
- [ ] `scheduler::history_covers_replay`: 3 paged and 2 NIP-77 replay relays, 2 months each: the written windows of the closed sessions (`sessions FINAL`) hold every replay id; each cursor moves only after its epoch ack; with the ack held for 3 plan steps no window is asked twice (request log); `neg::local_set_own_sightings_only`
- [ ] `neg::wanted_survives_crash`: `kill -9` with open `wanted` rows; after the restart they are fetched, sightings written, rows deleted
- [ ] `scheduler::body_fetch_order`: a body the announcer refuses comes from the holder with the fewest bytes served; 3 failures give `missing`, `unserved` and `interrupted`. `scheduler::sole_announcer`: one that never serves is asked 3 times (request log), then `missing` 1
- [ ] `scheduler::rate_limited_fetch_ends`: hostile: 2 replay relays, each the sole announcer of 1 id in its own history month, answer every by-id `REQ` with `CLOSED rate-limited:` (1 h). On paused time each session ends `refused`, `t_from = t_to`, within 2 plan steps; none starts in a pause; both windows close and a third relay gets a third month; over 3 pauses: one by-id `REQ` per pause, each `wanted` row at `attempts` 0
- [ ] `scheduler::registry_change_interrupts`: a relay set to `blocked` loses its actor at the next read; its open sessions end `interrupted` at the last instant read
- [ ] `scheduler::probe_writes_class`: a relay with no class is probed at start (its row holds `class`, `probed_at`, `page`), and again after 3 NIP-77 errors in a row
