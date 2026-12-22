Title: prune --marked --to lean|meta lowers every event that is deleted, vanished or expired
Type: Feature
Labels: critical
Milestone: v0.5
Lane: store-ops
Depends on: v05-store-lowered-row, v05-data-expiration-table, #694

**Goal.** An operator lowers the marked events that the record already holds with one command, and the day job has the same action to call.

**Context.** `docs/spec/data.md#marked-level` ("The action", the table of what follows), `docs/spec/data.md#prune` (forms, steps, `prune_log` shapes), `docs/spec/data.md#compaction` (the 90-day rule), `docs/spec/cli.md#prune` (grammar, session), `docs/spec/config.md#prune`. The forms of today: `crates/store/src/ops/prune.rs`, `prune/{keys,level,room}.rs`. Measured on 3,522 events in 25 partitions: copy 0.2 s, lightweight delete 3.8 s per partition.

**Design.** `store::ops::prune::marked::lower(keys, to, arg)` is one `prune_log` action with `what = 'level'`: step 1 the keys, step 2 per partition the `tags` rows that go (at `meta`) and then the lowered copy, step 3 nothing; the end adds to `repeats.rows` and sets the mark that the caller names (`pruned_at` or `lowered_at`). No key: no row. It takes the lock `prune` and no pause of collect. The command selects per partition: `expiration` up to the last closed day, and `deletion` by id, coordinate and author (`ALL_RELAYS`), never kinds 5 and 62. Compaction reads `lowered_at`: older than 90 days, the partition is due. Hostile, race and restricted cases: an id that ends with a zero byte (`toString` drops it: `substring`); a kind 5 of another author; a coordinate request older than the version; no room for a partition (`prune-no-room`, as the other rewrites). Out of scope: the day's selection (#v05-data-marked-step).

**Acceptance**
- [ ] `prune::marked_form`: on a fixture with each reason, each confounding case above, an event already at `meta` and a kind 5 that expired, the lowered ids equal the direct query of the marks; marks, sightings, `first_seen` and every statistics table are unchanged; at `meta` the locator `tags` keeps the `d` row alone
- [ ] `prune::marked_twice_writes_nothing`: a second run writes no row of `events` and no `prune_log` row; `--dry-run` prints the counts per reason and writes nothing
- [ ] `compact::lowered_after_90_days` (injected clock): 89 days nothing, 91 days one rewrite, after which `system.parts` holds one row per id
- [ ] `presence::level_removes_nothing`: `bb.presence` of a lowered event answers as before
