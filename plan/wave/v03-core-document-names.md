Title: The v0.3 documents take the names of the vocabulary, tokens for closed lists, and one meaning each for null, absent and zero
Type: Feature
Labels: critical
Milestone: v0.3
Lane: core, store, app

**Goal.** `bigbrotr.event/1`, `sightings/1`, `relays/1`, `relay/1`, `sessions/1` and `checks/1` print the names of `docs/spec/README.md#vocabulary`, so that a reader meets one name for one thing before any release.

**Context.** `docs/spec/api.md#names` (each earlier name and its name; this issue takes the rows of these six documents), `#conventions` (the rows "Unknown is not zero", "Missing words", "Enumerations", "Shares, ranges, spans"), `docs/spec/README.md#vocabulary`. The types are in `crates/core/src/doc/` (`event.rs`, `relay.rs`, `presence.rs`), their golden files in `crates/core/tests/golden/`, the committed schema `crates/core/schemas/event-1.json`. `crates/core/tests/doc.rs` compares each `$ curl` example of `api.md` with its golden file; `store::lookup` fills the documents and `bigbrotr::render` prints them.

**Design.** The renames of the table whose issue is this one: `insert_day`; `marks.deletion_requested`, `marks.vanish_requested`; `presence.gone`, `gone_by_cause`; `transitions[].change`; `import_id` (`null` for this installation) and `"session": null`; `alias`; `received {last_24h, total, rejected, announced}`; `"last"` for a span; `open_p50_ms`, `read_p50_ms`; `seen_on_no_other`; `covered_share`, `weighted_share`; `history.t_from`; the six tokens of `missing`. The same pull request changes the examples of `api.md` and `cli.md`, the golden files, `event-1.json`, the fills of `store::lookup` and the words of the renderers. Every nullable key of these shapes is `required` in its schema; the optional keys are the list of "Unknown is not zero". Each schema gets `$id` (its `format` name) and hex patterns for `id`, `pubkey` and `sig`; no description says when a field was built. Out of scope: `status/1`; the page of the relays of an event (#v04-core-event-relays); the views (#v03-store-schema-view-names).

**Acceptance**
- [ ] `doc::names_of_the_vocabulary`: each golden document of the six reads and writes back unchanged with the new keys, and a document with an earlier key (`ins`, `copies`, `stopped`, `src`) fails its schema
- [ ] `doc::no_value_absent_zero`: for each of the six schemas, every key that can be `null` is `required`, the optional keys are exactly those of `api.md#conventions`, and an imported sighting has `"session": null` and its `import_id`
- [ ] `doc::closed_lists_are_tokens`: every value of a closed list in the six golden documents is a snake_case token, but for a check reason and a state reason, which keep their hyphen
- [ ] The example tests of `crates/core/tests/doc.rs` and `render::golden_texts` pass with the changed examples of `api.md` and `cli.md`
- [ ] `lookup::documents_with_vocabulary_names` (real engines): `bigbrotr event <id> --json` and `relay show <url> --json` on a fixture with an imported sighting, a marked event and a `gone` transition print the keys above with the values of the test's own SQL
