Title: The list, count, author, coverage and statistics documents take the names of the vocabulary, and a cut is as_of with its source
Type: Feature
Labels: critical
Milestone: v0.4
Lane: core
Depends on: v03-core-document-names

**Goal.** The document types of v0.4 that `core::doc` already holds print the names of the vocabulary before the commands that fill them are built, so that #685, #700, #701 and #702 build on the settled shapes.

**Context.** `docs/spec/api.md#names` (the rows that name this issue), `#cut` ("One `cite` format", "The cut in the words of the vocabulary", "The cut names its source"), `#res-stats` ("The keys of every statistics document"), `#counts`, `#res-author` (`declared_since`, `first_insert_day`). The types: `crates/core/src/doc/` (`events.rs`, `count.rs`, `author.rs`, `coverage.rs`, `cut.rs`, `stats/`), with their golden files and the tests of `crates/core/tests/doc.rs` that read `api.md`: the examples, `cite_format`, `v08_keys_of_api_md`.

**Design.** An item of `events/1` is `{"event", "level", "marks", "arrived_ms"}`. `count/1`: `basis` is `distinct_ids` or `statistics`, and `plan`. `Cut`: `as_of` (a date), `source {name, npub}`; `Cut::cite` takes the source and writes the one form of `api.md#cut`, `unnamed installation` with no name and no key. Every statistics document has the one key order: `meaning` and `params` (with `period`) after `format`, the fields of the question, `kept` on the three month questions, no `as_of_ms`; `v08_keys_of_api_md` reads that order, and the two sentences on the pages of v0.8 and v0.10 leave `api.md`. An item with periods has `start`. `relays_min`, `relays_max`; `*_share` for every part of a whole; `seen_on_no_other`; `reachable_share`, `measured_s`; `msat_p50`; `targets.coordinate`; a bucket `{from_ms, to_ms}`. The questions `authors` and `spot_checks`, golden files renamed. `author/1`: `relay` in `relay_list` and `found_on`; `seen`, `expected`, `share` with `"last": "90d"`; `declared_since`; `first_insert_day`; `notes` (every kind 1). The same pull request changes the examples and the "Earlier names" lines of `api.md` and takes its rows out of `#names`. Out of scope: the reads that fill these documents; the source values (#v04-app-identity-source); `over_budget` (#v04-store-event-requests-over-budget); the texts of `meaning` (#700).

**Acceptance**
- [ ] `doc::v04_names_of_the_vocabulary`: each golden document of `events`, `count`, `author`, `coverage` and every `stats.*` reads and writes back unchanged with the new keys, and an earlier key (`ins_max`, `as_of_ms` on a statistic, `relays_from`, `share_90d`, `msat_median`) fails its schema
- [ ] `cut::cite_names_its_source`: `Cut::cite` of each question starts with the name and the `npub`, holds "as of insert day" and the date of `as_of`; with no name it starts with the `npub`, with neither with `unnamed installation`
- [ ] `doc::statistics_keys_in_order`: every statistics golden document has its keys in the order of `api.md#res-stats`, and `v08_keys_of_api_md` passes on the one sentence
- [ ] The example tests of `crates/core/tests/doc.rs` pass with the changed examples of `api.md`, `stats.authors` and `stats.spot_checks` among them
