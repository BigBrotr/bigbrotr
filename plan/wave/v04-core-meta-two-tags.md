Title: A meta row keeps the tags d and expiration, and no document has the cause not_classifiable
Type: Feature
Labels: critical
Milestone: v0.4
Lane: core, store, store-schema, store-ops, serve

**Goal.** An event stored at `meta` keeps the first `d` tag of an addressable kind and the first `expiration` tag, so its address, its version and its mark `expired` hold at every level, and every gone copy has a cause.

**Context.** `docs/spec/data.md#levels` (the rule and its SQL), `#current-state` (row "Levels"), `#fold`; `docs/spec/api.md#res-event` (`versions`); `docs/spec/statistics.md#removal-causes` (five causes). Today `meta` keeps no tag: `Epoch::body` in `crates/store/src/writer.rs`, `poorer_columns` in `crates/store/src/writer/level.rs`; the readers take the `d` of a `meta` row as unknown: `crates/query/src/walk.rs`, `crates/store/src/lookup/event.rs` (`first_d`, `versions`).

**Design.** One function of `core` gives the tags that a level keeps, each cut to its first two elements; `Epoch::body` uses it, and `poorer_columns` is its SQL twin. The locator `tags` follows the stored tags. The readers lose their `meta` case for `d`; the documents keep `tags` `null` at `meta`. `not_classifiable` leaves `crates/core/src/doc/`, `event-1.json` and the golden files; `level_raise::Table` loses `current`, which no raise marks.

The texts that become false change: in `0001_record.sql` "[] at level meta" (`events.tags` and four views), "meta also drops tags" and "keep no tags" (`bb.tagged`), with `SCHEMA.md`; the two texts of `prune --to meta`. The new fingerprint makes `migrate` refuse a database with older `meta` rows, whose `[]` would give all addressable events of one author and kind one address. No code converts them: the database is made new (staging: at its next install).

Edges: `["d"]` with no value (kept, read as `''`); a `d` of 500 KB (kept whole); a `d` on another kind (not kept); two `expiration` tags (the first). Out of scope: `current` (#694), the mark `expired` of the document (#693), the class of a gone copy (#744), `design/`.

**Acceptance**
- [ ] `writer::meta_keeps_two_tags`: at `meta` an addressable event with `d`, `expiration`, `e` and `p` tags is stored with `[["d", v], ["expiration", t]]`, a kind 1 event with its `expiration` alone, one with neither with `[]`; the locator `tags` holds the `d` row alone
- [ ] `prune::to_meta_equals_writer`: the rows that `prune --kind K --to meta` writes equal, field by field, those that the writer stores for the same events at `meta`
- [ ] `lookup::meta_address`: an addressable event at `meta` is found by its address, has `versions` 3 for three stored versions, and the two older ones have `marks.replaced` true; its document has `tags` `null`
- [ ] `grep -rn not_classifiable crates` finds nothing, and the tests of `crates/core/tests/doc.rs` pass
