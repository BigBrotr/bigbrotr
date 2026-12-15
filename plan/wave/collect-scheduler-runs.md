Title: collect runs the history plan: probes, sessions with ids, wanted bodies, final rows, cursor moves and registry changes
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect
Depends on: #591, net-fetch-end-pieces, store-scheduler-doors, collect-scheduler-rules

Replaces: #584

**Goal.** The role runs `collect::scheduler`: it probes relays, opens windows and history sessions with ids, fetches `wanted` bodies, writes each final session row and cursor move, and stops the actor of a relay that leaves `active`.

**Context.** #584 less #app-relay-sync and #app-relay-probe-writes. Found on `dev` 94fac5a: no history credit before #591; no end of `Handle::fetch` (#net-fetch-end-pieces); no `Store` call for the registry, the probe fields, `wanted` or coverage (#store-scheduler-doors). Rules: #575, #collect-scheduler-rules. Spec: `docs/spec/collect.md#scheduler`, `#sessions`, `#nip77`, `#relays`, `#class` (when to probe), and "What history asks" of plan PR #1358 (`#history-asks`).

**Design.** Every 30 s one task reads the registry, `relay_status` and the coverage and runs one `plan::next` step; one window scan fills the map and the local sets; each `Assign::History` becomes `Handle::history` with an id from `pg::next_session_id`. A `SessionEnd` becomes the final row and, after its epoch is acknowledged, the cursor move; collect holds it in memory until then. Wanted ids go to `Handle::fetch` in the order of `scheduler::fetch`; each `Fetched` counts one attempt per missed id; a NEG session ends when its last id is fetched or `missing`. Out of scope: spot checks (#586), revisits.

**Acceptance**
- [ ] `scheduler::history_covers_replay`: 3 paged and 2 NIP-77 replay relays, 2 months each; the written windows of the closed sessions, by SQL on `sessions FINAL`, hold every replay id by its `created_at`; each cursor moves only after its epoch is acknowledged; `neg::local_set_own_sightings_only`
- [ ] `neg::wanted_survives_crash`: `kill -9` with open `wanted` rows; after the restart they are fetched, their sightings written, the rows deleted
- [ ] `scheduler::body_fetch_order`: a body that the announcer refuses comes from the holder with the fewest bytes served; 3 failures put the id in `missing` and `unserved`, and the session ends `interrupted`
- [ ] `scheduler::refused_windows_not_asked_again`: a replay relay that ends a month `refused_age`, and one that answers its history `REQ` with `CLOSED restricted:`, get no request at or below that window before the next probe, by the replay's request log; the `refused_size` window of an unflagged relay is walked by paged `REQ`
- [ ] `scheduler::registry_change_interrupts`: a relay set to `blocked` loses its actor at the next 30 s read; its open sessions end `interrupted` at the last instant read
- [ ] `scheduler::probe_writes_class`: a relay with no class is probed at start and its `relay_status` row holds `class`, `probed_at` and `page`; a relay with 3 NIP-77 errors in a row is probed again
