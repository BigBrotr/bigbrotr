Title: One prune action lowers the events of a list of keys, and finishes first what an earlier one left
Type: Feature
Labels: critical
Milestone: v0.5
Lane: store-ops
Depends on: v05-store-lowered-row

**Goal.** The day job and the command lower marked events with one logged action, which needs little room and never runs twice for one selection.

**Context.** `docs/spec/data.md#marked-level` ("The action", "When the rest is gone"), `docs/spec/data.md#prune` (forms, steps, "Rewrites under a full disk"), `docs/spec/data.md#small-record` (the `prune_log` shapes). The forms of today: `crates/store/src/ops/prune.rs`, `prune/{keys,level,room}.rs`.

**Design.** `store::ops::prune::marked::lower(select, to, arg, mark)` is one `prune_log` action with `what = 'level'`: step 1 the keys that `select` (SQL of the caller) gives, step 2 per partition the `tags` rows that go (at `meta`) and then the lowered copy, step 3 nothing; the end adds to `repeats.rows` and sets the mark that the caller names (`pruned_at` or `lowered_at`). The selection is read once before the row: no key, no row. A `running` row at step 0 is ended with the keys that it has. It takes the lock `prune` and no pause of collect. Before its own row it ends a `running` row of this form. Its room is the rows to write times the bytes per row of the partition. Hostile, race and restricted cases: a key of an event that a prune removed (nothing is written); the lock held by another prune (the caller gets "busy"); no room. Out of scope: who selects (#v05-data-marked-step, #v05-ops-prune-marked), the compaction (#v05-ops-marked-leaves-disk).

**Acceptance**
- [ ] `prune::lower_by_keys`: events at `full`, `lean` and `meta` and one lowered before, in 3 partitions, to `lean` and to `meta`: each row, the `prune_log` row and `repeats` are as `docs/spec/data.md#marked-level` says; sightings, marks and `first_seen` are unchanged; at `meta` the locator `tags` keeps the `d` row alone
- [ ] `prune::marked_twice_writes_nothing`: a second run with the same keys, and a run with no key, write no row of `events` and no `prune_log` row
- [ ] `prune::lower_finishes_running_row`: with a `running` row of this form at step 0 with a part of its keys, and with one at step 1, a start of maintain and a new call each end it, then the new call runs its own; `prune_keys` holds no row after it; a `running` row of another form stays as it is
- [ ] `prune::lower_room_is_its_rows`: with free space for the rows but not for the partition it passes; with none for the rows it stops with `prune-no-room`, and its row stays `running`
- [ ] `presence::level_removes_nothing`: `bb.presence` of a lowered event answers as before
