Title: The day job lowers each event on the day it becomes deleted, vanished or expired
Type: Feature
Labels: critical
Milestone: v0.5
Lane: data
Depends on: v05-ops-lower-action, v05-data-expiration-table, #694

**Goal.** Below the level `full`, an event loses its content when the insert day closes on which its author took it back or it expired, also when it was already marked at its first copy.

**Context.** `docs/spec/data.md#marked-level` ("When": the three selections; "A mark with no new row"), `docs/spec/statistics.md#day-job` (the step `marked`: last, after `deletion` and `expiration`; its `derived` row), `docs/spec/statistics.md#level-raise` (rules 3 and 4). Measured: the selections of one day on 2.0 M events with 24,040 requests took 1.4 to 1.6 s.

**Design.** The options of the day job and of the rebuild gain `marked: Level`, `full` by default (maintain gives the value: #v05-app-key-marked). `crates/jobs/sql/marked.sql` holds the three selections, and the step hands them to the action of #v05-ops-lower-action with `"day"` in `arg` and `lowered_at`. Selection 1 reads `day_new` for the new requests, `id_index` for the ids, the `events` key for coordinates and authors; selection 2 `day_new` with `deletion`; selection 3 `expiration`. With `full` the step moves its checkpoint and reads nothing. A rebuild of `deletion` that a `level_raise` mark queued hands over, before its exchange, the events that a row of `deletion_next` names and none of `deletion` does. Hostile, race and restricted cases: a request and its target new on one day; the request stored first; a request with 2,000 `e` tags; a vanish for a list of relays (no mark); a `prune` that holds the lock (the step waits for the next check, the other tables go on).

**Acceptance**
- [ ] `marked::selects_like_direct`: over 5 insert days with each case above, the lowered ids of each day equal the direct query of what became marked on that day
- [ ] `marked::each_case_of_first_copy`: an event expired at its first copy, one whose kind 5 is stored, and one whose author vanished are written at the level of their kind and lowered when the day closes; a later copy adds its sighting and leaves them lowered
- [ ] `marked::value_changes`: `full` for two days, then `lean`: the events of the two days stay `full`, those of the third are `lean`; then `full`: the lowered stay `lean`
- [ ] `marked::kind_below_the_key`: a marked kind 7 stored at `meta` stays `meta` with `lean`
- [ ] `marked::mark_with_no_new_row`: a kind 5 stored at `meta` gets its tags with its old `ins`; the rebuild that the raise queued lowers its target, and leaves whole an event that was marked before
