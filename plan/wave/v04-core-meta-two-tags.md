Title: A meta row keeps the tags d and expiration, and no document has the cause not_classifiable
Type: Feature
Labels: critical
Milestone: v0.4
Lane: core, store, serve

**Goal.** An event stored at `meta` keeps the first `d` tag of an addressable kind and the first `expiration` tag, so its address, its version and its mark `expired` hold at every level, and every gone copy has a cause.

**Context.** `docs/spec/data.md#levels` (the rule and its SQL), `docs/spec/data.md#current-state` (row "Levels"), `docs/spec/api.md#res-event` (`versions`), `docs/spec/statistics.md#removal-causes` (five causes). Today `meta` keeps no tag: `Epoch::body` in `crates/store/src/writer.rs`, `poorer_columns` in `crates/store/src/writer/level.rs`; and the readers take the `d` of a `meta` row as unknown: `crates/query/src/walk.rs` (`d` `NULL`), `crates/store/src/lookup/event.rs` (`first_d`, `versions`). `not_classifiable` is a field of `crates/core/src/doc/{event,relay,presence}.rs`, `crates/core/schemas/event-1.json` and the golden files.

**Design.** One function of `core` gives the tags that a level keeps, each as `[name, value]`; `Epoch::body` uses it, and `poorer_columns` is its SQL twin of `docs/spec/data.md#levels`. The locator `tags` follows the stored tags, so a `meta` event has its `d` row there and no other. The readers lose their `meta` case for `d`; the documents keep `tags` `null` at `meta`. `not_classifiable` leaves the types, the schema (the documents settle at the tag `0.10.0`), the golden files and `design/study/` (`names.html`, `tools/sample.py`, `tools/routes/relay.py`). Hostile, race and restricted cases: a tag `["d"]` with no value (kept as it is, read as `''`); a `d` of 500 KB (kept whole, one tag); a `d` on a kind that is not addressable (not kept); two `expiration` tags (the first). Out of scope: `current` and its level raise (#694), the class of a gone copy (#744), the level of marked events (#v05-store-lowered-row).

**Acceptance**
- [ ] `writer::meta_keeps_two_tags`: at `meta` an addressable event with `d`, `expiration`, `e` and `p` tags is stored with `[["d", v], ["expiration", t]]`, a kind 1 event with its `expiration` alone, and one with neither with `[]`; the locator `tags` holds the `d` row alone
- [ ] `prune::to_meta_equals_writer`: the rows that `prune --kind K --to meta` writes equal, field by field, those that the writer stores for the same events at `meta`
- [ ] `lookup::meta_address`: an addressable event at `meta` is found by its address, has `versions` 3 for three stored versions and `marks.expired` true once its time passed; its document has `tags` `null`
- [ ] `grep -rn not_classifiable crates design` finds nothing, and the document tests of `crates/core/tests/doc.rs` pass
