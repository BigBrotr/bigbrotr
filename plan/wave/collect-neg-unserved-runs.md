Title: collect gives each NEG session's Tally its acked sightings, so every need id of an ok session has a sighting on its relay or is counted unserved
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect
Depends on: #584, collect-neg-unserved, store-neg-unserved-window, store-schema-presence-unserved

**Goal.** In the running role, each need id of an `ok` `neg` session has a sighting on the session's relay or counts in its `missing` and `unserved` (`docs/spec/collect.md#nip77`, "Unserved ids"), in every order of a body and the third failure.

**Context.** Review of plan PR #1424, must-fix 2: the third failure deletes every `wanted` key of the id (store-scheduler-doors of plan PR #1383); a body whose epoch comes after it finds no announcer, so the relay gets no sighting. The count at the final row is race-free only when `Tally::sighted` comes from the epoch acks. #584 (its replacement `collect-scheduler-runs` closes it) runs the sessions and calls `Tally::failed` and `Tally::end`; this issue adds the acked sightings and checks the whole path.

**Design.** At each epoch ack, collect calls `Tally::sighted(id)` of each open NEG session of the relay for each `req` or `neg` sighting of a need id of that session in the epoch; the final row reads the Tally after the acks it has. No new state on disk. Out of scope: the rule (#collect-neg-unserved), presence (#store-schema-presence-unserved).

**Acceptance**
- [ ] `neg::unserved_race_end_to_end`: the failing order on replay relays, through the role: R announces E with no body; the third attempt for E goes out; E's body comes on the live socket of relay D and is admitted; the holder answers `EOSE`, so E fails and leaves `wanted`; then E's epoch commits with no announcer. The session of R ends `ok`, `sessions FINAL` holds `missing` 1 and `unserved` [E], and `bb.presence(E, R)` is not `absent`. The order is set by the replay request log and held acks, no sleep
- [ ] `neg::unserved_reverse_order`: E's epoch with R's `neg` sighting is acked before the holder answers the third attempt with `EOSE`: `missing` 0 and R has a sighting of E
- [ ] `neg::need_ids_sighted_or_counted`: hostile and restricted: 3 NIP-77 replay relays, 2 months each, one relay never serves 5 ids (one of kind 1059) and answers by-id `REQ`s with `auth-required:`, bodies arriving on other sockets in random order: for every `ok` `neg` row of `sessions FINAL` each need id has a sighting on its relay or is in `unserved`, and `missing` is at least the ids without one (a sighting acked after the final row may be counted too)
