Title: The v0.3 documents take the names of the vocabulary, tokens for closed lists, and one meaning each for null, absent and zero
Type: Feature
Labels: critical
Milestone: v0.3
Lane: core, store, app

**Goal.** `bigbrotr.event/1`, `relays/1`, `relay/1`, `sessions/1` and `checks/1` print the names of `docs/spec/README.md#vocabulary`, so that a reader meets one name for one thing before any release.

**Context.** `docs/spec/api.md#names` (each earlier name, its name and its issue; this issue takes the rows that name it), `#conventions` (the rows "Unknown is not zero", "Missing words", "Enumerations", "Shares, ranges, spans"), `docs/spec/README.md#vocabulary`. The types are in `crates/core/src/doc/` (`event.rs`, `relay.rs`, `presence.rs`), their golden files in `crates/core/tests/golden/`, the committed schema `crates/core/schemas/event-1.json`. `crates/core/tests/doc.rs` compares each `$ curl` example of `api.md` with its golden file; `store::lookup` fills the documents. `bigbrotr.sightings/1` is not in this issue: #v04-core-event-relays replaces it, and until then it changes only where it shares a type with `event/1` (the summary `presence`).

**Design.** The renames of the rows: `insert_day`; `marks.deletion_requested`, `marks.vanish_requested`; `presence.gone`, `gone_by_cause`; `received {last_24h, total, rejected, announced}`; `"last"` for a span; `open_p50_ms`, `read_p50_ms`; `"socket": "connected"` in the example and the golden file, as the code writes; `seen_on_no_other`; `covered_share`, `weighted_share`; `history.t_from`; the five tokens of `missing` that `core::doc::MissingWord` has. The same pull request changes the examples and the "Earlier names" lines of `api.md`, the examples of `cli.md`, the golden files, `event-1.json`, the fills of `store::lookup` and the words of the renderers, and takes its rows out of `api.md#names`. Every nullable key of these shapes is `required` in its schema; the optional keys are the list of "Unknown is not zero". Each schema gets `$id` (its `format` name) and hex patterns for `id`, `pubkey` and `sig`. Out of scope: `status/1`; the views (#v03-store-schema-view-names).

**Acceptance**
- [ ] `doc::names_of_the_vocabulary`: each golden document of the five reads and writes back unchanged with the new keys, and a document with an earlier key (`ins`, `copies`, `stopped`) fails its schema
- [ ] `doc::no_value_absent_zero`: for each of the five schemas, every key that can be `null` is `required`, and the optional keys are exactly those of `api.md#conventions`
- [ ] `doc::closed_lists_are_tokens`: every value of a closed list in the five golden documents is a snake_case token, but for a check reason and a state reason, which keep their hyphen
- [ ] The example tests of `crates/core/tests/doc.rs` and `render::golden_texts` pass with the changed examples of `api.md` and `cli.md`
- [ ] `lookup::documents_with_vocabulary_names` (real engines): `bigbrotr event <id> --json` and `relay show <url> --json` on a fixture with a marked event and a `gone` transition print the keys above with the values of the test's own SQL
