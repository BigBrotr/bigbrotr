Title: Load test row 0 judges each ok history session against every event that its relay holds in the window, read from the history store
Milestone: v0.2
Lane: measure
Depends on: v02-replay-history-store

**Goal.** Row 0 (`docs/EXIT.md#load-test`) covers history held, not only history sent: every event that a store relay holds inside the window of an `ok` history session has a sighting for that relay, but an id that a `neg` session counted unserved; per `ok` `neg` session the ids without a sighting are at most its `missing`, each in its `unserved` when `missing` is at most the limit of that list.

**Context.** Part of the restructure of #1372. `crates/replay/src/loadtest/row0.rs` compares the served log with `sightings FINAL` by its own SQL, so a held event that no frame carried (a page cut short, a NEG range that the relay never listed) is judged by nothing. Sessions and their windows `[t_from, t_to)`: `docs/spec/data.md#sessions`; unserved ids: `docs/spec/collect.md#nip77`; the row 3 phase that runs it: `docs/spec/code.md#load-row3`.

**Design.** After the load and the quiesce, the harness reads the closed `ok` history sessions of the store relays, takes from the `Store` the pairs of each relay inside each window, writes them into a harness table `held (relay, id, session)` in ClickHouse in pieces, and counts `missing` by its own SQL against `sightings FINAL`, beside the served-log check of the steps. `extra` stays a check of the served log. Out of scope: the row 3 phase (#v02-loadtest-row3).

**Acceptance**
- [ ] `row0::held_without_sighting_is_missing` (engines): a seeded `ok` `req` session and a store whose relay holds 3 events in its window and 1 outside; with sightings for 2 of the 3: `missing` 1; the event outside the window and a sighting of it change nothing; a sighting inserted after the session row (a later epoch, race) counts
- [ ] `row0::unserved_is_not_missing` (engines): an `ok` `neg` session with `missing` 2 and both ids in `unserved`: `missing` 0; with 3 held ids without a sighting and `missing` 2: those 3 count
- [ ] `row0::window_edges` (engines): a held event at `t_from` is judged, one at `t_to` is not; kinds 4 and 1059 are judged like any kind (restricted)
- [ ] `row0::planted_loss_found` (engines, hostile): a short real session against a store relay, then one of its sightings deleted (`ALTER TABLE ... DELETE` with `mutations_sync`): `missing` 1, so the check can fail
