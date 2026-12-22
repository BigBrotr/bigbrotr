Title: The list, count, author, coverage and statistics documents take the names of the vocabulary, and a cut is as_of with its source
Type: Feature
Labels: critical
Milestone: v0.4
Lane: core
Depends on: v03-core-document-names

**Goal.** The document types of v0.4 that `core::doc` already holds print the names of the vocabulary before the commands that fill them are built, so that #685, #700, #701 and #702 build on the settled shapes.

**Context.** `docs/spec/api.md#names` (the rows of `events`, `count`, `author`, `coverage` and the statistics documents), `#cut` ("The cut in the words of the vocabulary", "The cut names its source"), `#res-stats` ("The keys of every statistics document"), `#counts`, `#res-author` (`declared_since`, `first_insert_day`), `#res-event` (`deletion_request`). The types: `crates/core/src/doc/` (`events.rs`, `count.rs`, `author.rs`, `coverage.rs`, `cut.rs`, `stats/`), with their golden files and the example tests of `crates/core/tests/doc.rs`.

**Design.** An item of `events/1` is `{"event", "level", "marks", "arrived_ms"}`. `count/1`: `basis` is `distinct_ids` or `statistics`, and `plan`. `Cut`: `as_of` (a date), `source {name, npub}`; `Cut::cite` starts with the source and says "as of insert day". A statistics document has `meaning` and `params` (with `period`) and no `as_of_ms`; an item of a question with periods has `start`. `relays_min`, `relays_max`; `*_share` for every part of a whole; `seen_on_no_other`; `reachable_share`, `measured_s`. The questions `authors` (`stats.authors`) and `spot_checks` (`stats.spot_checks`), with their golden files renamed. `author/1`: `relay` in `relay_list` and `found_on`; `seen`, `expected`, `share` with `"last": "90d"`; `declared_since`; `first_insert_day`; `notes`. `event/1` gains `deletion_request` and `vanish_request`. The word `over_budget` of `missing`. The same pull request changes the examples of `api.md`. Out of scope: the reads that fill these documents; the texts of `meaning` (#700 writes each from `docs/spec/statistics.md`).

**Acceptance**
- [ ] `doc::v04_names_of_the_vocabulary`: each golden document of `events`, `count`, `author`, `coverage` and every `stats.*` reads and writes back unchanged with the new keys, and an earlier key (`ins_max`, `as_of_ms` on a statistic, `relays_from`, `share_90d`) fails its schema
- [ ] `cut::cite_names_its_source`: `Cut::cite` of each question starts with the name and the `npub`, holds "as of insert day" and the date of `as_of`; with no name it starts with the `npub`
- [ ] `doc::statistics_keys_in_order`: every statistics golden document has `meaning` and `params` after `format`, and the envelope keys in the order of `api.md#res-stats`
- [ ] The example tests of `crates/core/tests/doc.rs` pass with the changed examples of `api.md`, `stats.authors` and `stats.spot_checks` among them
