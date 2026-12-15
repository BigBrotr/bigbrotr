Title: collect gives the Tally of each open NEG session its acked sightings and each third failure of its wanted ids, so every need id of an ok session has a sighting on its relay or is counted unserved
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect
Depends on: #584, collect-neg-unserved, store-neg-unserved-window, store-schema-presence-unserved

**Goal.** In the role, each need id of an `ok` `neg` session has a sighting on its relay or counts in its `missing` and `unserved` (`docs/spec/collect.md#nip77`), in every order of a body and the third failure, on every relay that announced the id.

**Context.** Plan PR #1424: the third failure deletes every `wanted` key of the id (store-scheduler-doors, plan PR #1383): a body whose epoch comes later finds no announcer, and a second relay that announced the id would end `ok` with `missing` 0, a false `absent` later. #584 (its replacement `collect-scheduler-runs`) runs the sessions and gives a Tally its wanted ids and the failures of its own requests; this issue adds the rest.

**Design.** The third failure of an id goes to `Tally::failed` of every open NEG session that has the id in `wanted`, and closes the id there. A session calls `Tally::wanted(id)` before it writes the row, so no failure misses it. At each epoch ack, collect calls `Tally::sighted(id)` of each open NEG session of a relay for each sighting on that relay in the epoch. The final row reads the Tally after the acks it has. Out of scope: the rule, presence.

**Acceptance**
- [ ] `neg::unserved_race_end_to_end`: through the role on replay relays: R announces E with no body; the third attempt for E goes out; E's body comes on the live socket of relay D; the holder answers `EOSE`, so E leaves `wanted`; then E's epoch commits with no announcer. R's session ends `ok`, `sessions FINAL` holds `missing` 1 and `unserved` [E], and `bb.presence(E, R)` is not `absent`. Order by the replay request log and held acks, no sleep
- [ ] `neg::unserved_reverse_order`: E's epoch with R's `neg` sighting is acked before the holder answers the third attempt with `EOSE`: `missing` 0 and R has a sighting of E
- [ ] `neg::need_ids_sighted_or_counted`: hostile and restricted: 3 NIP-77 replay relays; one never serves 5 ids (one of kind 1059) and answers by-id `REQ`s with `auth-required:`; it and a second relay announce an id F that no relay serves, both sessions open at F's third failure; bodies arrive on other sockets in random order. For every `ok` `neg` row of `sessions FINAL` each need id has a sighting on its relay or is in `unserved`, and `missing` is at least the ids without one; both final rows that announced F hold it in `unserved`
