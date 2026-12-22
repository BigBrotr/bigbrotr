Title: A meta row keeps the tags d and expiration, and no document has the cause not_classifiable
Type: Feature
Labels: critical
Milestone: v0.4
Lane: core, store, store-schema, store-ops, serve

**Goal.** An event stored at `meta` keeps the first `d` tag of an addressable kind and the first `expiration` tag, so its address, version and mark `expired` hold at every level, and every gone copy has a cause.

**Context.** `docs/spec/data.md#levels` (the rule and its SQL), `#current-state`, `#fold`; `docs/spec/api.md#documents` (the `DECISIONS.md` row of the removal causes takes the key out of a settled document). Today `meta` keeps no tag: `Epoch::body` in `crates/store/src/writer.rs`, `poorer_columns` in `writer/level.rs`; the readers take its `d` as unknown: `crates/query/src/walk.rs`, `crates/store/src/lookup/event.rs`.

**Design.** One function of `core` gives the tags that a level keeps; `Epoch::body` uses it, and `poorer_columns` is its SQL twin. The locator `tags` follows the stored tags. The readers lose their `meta` case for `d`; the documents keep `tags` `null` at `meta`. `level_raise::Table` loses `current`.

`not_classifiable` leaves the code and the text that `crates/core/tests/doc.rs` compares with it in this one PR, with a `Spec change:` line: `crates/core/src/doc/`, `event-1.json`, the golden files; the row of `statistics.md#removal-causes`, the examples of `api.md#res-event`, `#res-sightings`, `#res-relays`, `#res-relay`, `#res-stats` and `cli.md#event`.

False comments change: in the ClickHouse `0001_record.sql` "[] at level meta", "meta also drops tags", "keep no tags", with `SCHEMA.md`; in the PostgreSQL one `level_raise.tbl`; the texts of `prune --to meta`. The new fingerprint makes `migrate` refuse a database with older `meta` rows, whose `[]` would give all addressable events of one author and kind one address: it is made new.

Edges: `["d"]` with no value (kept, read as `''`); a `d` of 500 KB; a `d` on another kind (not kept); two `expiration` tags (the first). Out of scope: `current` (#694), the mark `expired` of the document (#693), the class of a gone copy (#744), `design/`.

**Acceptance**
- [ ] `writer::meta_keeps_two_tags`: at `meta` an addressable event with `d`, `expiration`, `e` and `p` tags is stored with `[["d", v], ["expiration", t]]`, a kind 1 event with its `expiration` alone, one with neither with `[]`; the locator `tags` holds the `d` row alone
- [ ] `prune::to_meta_equals_writer`: the rows that `prune --kind K --to meta` writes equal, field by field, those that the writer stores for the same events at `meta`
- [ ] `lookup::meta_address`: an addressable event at `meta` is found by its address, also by the filter `addresses` of `Query`, has `versions` 3 for three stored versions, and the two older ones have `marks.replaced` true
- [ ] `grep -rn not_classifiable crates docs/spec` finds nothing, and `crates/core/tests/doc.rs` and `schemas.rs` pass
