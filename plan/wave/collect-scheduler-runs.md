Title: collect runs the history plan: probes, sessions with ids, wanted bodies, final rows, cursor moves and registry changes
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect
Depends on: #591, net-fetch-end-pieces, store-scheduler-doors, collect-scheduler-rules

Replaces: #584

**Goal.** The role runs `collect::scheduler`: probes, history sessions with ids, `wanted` bodies, final rows, cursor moves, and the stop of a relay that leaves `active`.

**Context.** #584 less #app-relay-sync and #app-relay-probe-writes. On `dev` 94fac5a: no history credit (#591), no end of `Handle::fetch` (#net-fetch-end-pieces), no `Store` call for the scheduler (#store-scheduler-doors). Rules: #collect-scheduler-rules. Spec: `docs/spec/collect.md#scheduler`, `#sessions`, `#nip77`, `#relays`, `#class`. Not here: the refused-window floor; `collect-history-stops` of plan PR #1358 adds it after this issue.

**Design.** Every 30 s one task reads the registry, `relay_status` and the coverage and runs one `plan::next` step; one window scan fills the map and local sets; each `Assign::History` becomes `Handle::history` with a session id. A `SessionEnd` becomes the final row and, after its epoch is acknowledged, the cursor move; collect holds it until then, and the plan reads its written window as covered. Wanted ids go to `Handle::fetch` in the order of `scheduler::fetch`; each `Fetched` counts one attempt per `missed` id, none for `unsent`; a NEG session ends when its last id is fetched or `missing`. Out of scope: spot checks (#586).

**Acceptance**
- [ ] `scheduler::history_covers_replay`: 3 paged and 2 NIP-77 replay relays, 2 months each; the written windows of the closed sessions (SQL, `sessions FINAL`) hold every replay id; each cursor moves only after its epoch is acknowledged; with the ack held for 3 plan steps (paused tokio time), no window is asked twice, by the replay's request log; `neg::local_set_own_sightings_only`
- [ ] `neg::wanted_survives_crash`: `kill -9` with open `wanted` rows; after the restart they are fetched, sightings written, rows deleted
- [ ] `scheduler::body_fetch_order`: a body the announcer refuses comes from the holder with the fewest bytes served; 3 failures give `missing` and `unserved`, and the session ends `interrupted`
- [ ] `scheduler::sole_announcer`: one replay relay announces an id under a host pause: its `wanted` row stays at `attempts` 0 until the pause ends, then the id is asked; a sole announcer that never serves it is asked 3 times (request log), and the session writes its final row with `missing` 1
- [ ] `scheduler::registry_change_interrupts`: a relay set to `blocked` loses its actor at the next read; its open sessions end `interrupted` at the last instant read
- [ ] `scheduler::probe_writes_class`: a relay with no class is probed at start and its `relay_status` row holds `class`, `probed_at` and `page`; a relay with 3 NIP-77 errors in a row is probed again
