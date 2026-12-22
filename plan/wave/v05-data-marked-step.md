Title: The day job lowers each event on the day it becomes deleted, vanished or expired, to the level of [collect] marked
Type: Feature
Labels: critical
Milestone: v0.5
Lane: data, app
Depends on: v05-ops-prune-marked, v05-app-key-marked, #2001

**Goal.** With `[collect] marked = "lean"` or `"meta"` an event loses its content when the insert day closes on which its author took it back or it expired, also when it was already marked at its first copy.

**Context.** `docs/spec/data.md#marked-level` ("When": the three selections), `docs/spec/statistics.md#day-job` (the step `marked`: last, after `deletion` and `expiration`; its `derived` row starts at the last closed day), `docs/spec/config.md#marked`. Measured: the three selections of one insert day on 2.0 M events with 24,040 requests took 1.4 to 1.6 s and held each of the 3,496 events that the direct query gives.

**Design.** `crates/jobs/sql/marked.sql` writes the keys of the three selections, and the step hands them to `prune::marked::lower` of #v05-ops-prune-marked with `"day"` in `arg` and `lowered_at`. Selection 1 reads `day_new` for the new requests, `id_index` for the ids, the `events` key for coordinates and authors; selection 2 `day_new` with `deletion`; selection 3 `expiration`. With `"full"` the step moves its checkpoint and reads nothing. maintain gives the key's value to the day job (one line in `crates/bigbrotr/src/maintain.rs`). Hostile, race and restricted cases: a request and its target new on one day; the request stored first; a request with 2,000 `e` tags; a vanish for a list of relays (no mark of the archive); a `prune` that holds the lock (the step waits for the next check, the other tables go on). Out of scope: events marked before the key was set (the command).

**Acceptance**
- [ ] `marked::selects_like_direct`: over 5 insert days with each case above, the lowered ids of each day equal the direct query of what became marked on that day
- [ ] `marked::each_case_of_first_copy`: an event expired at its first copy, one whose kind 5 is stored, and one whose author vanished are written at the level of their kind and lowered when the day closes; a later copy adds its sighting and leaves them lowered
- [ ] `marked::value_changes`: `"full"` for two days, then `"lean"`: the events of the two days stay `full`, those of the third are `lean`; then `"full"`: the lowered stay `lean`
- [ ] `marked::kind_below_the_key`: with `"7" = "meta"` and `marked = "lean"` a marked kind 7 stays `meta`
