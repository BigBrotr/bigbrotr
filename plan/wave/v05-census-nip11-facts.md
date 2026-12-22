Title: The nip11 check stores the fields it extracted with the document, and its conformance errors with their rule version in its row
Type: Feature
Labels: critical
Milestone: v0.5
Lane: census, store, store-schema
Depends on: #732, #728

**Goal.** Each `docs` row holds the fields that the census extracted (`facts`) under the newest rules, and each `nip11` row its conformance codes and rule version, so no reader parses again.

**Context.** `docs/spec/census.md#checks` (row `nip11`; the rules v1 with `cors`), `docs/spec/census.md#check-result` (`conformance`, `rule_version`, `docs`), `docs/spec/data.md#census-tables`, `DECISIONS.md` "The census extracts NIP-11 once". #732 builds the check, `census::nip11::extract` and the `docs` row on change, but no column held the fields, the codes or the version (review of PR #2216). The writer: `crates/store/src/writer/census.rs` (`CheckRow`).

**Design.** One numbered ClickHouse migration after the one of #728, declared `online`: `ADD COLUMN IF NOT EXISTS` of `checks.conformance` and `checks.rule_version`; `docs` comes from #728 as `data.md` writes it, `facts`, `rule_version` and `ReplacingMergeTree(rule_version)` included (comment on #728). `facts` has the keys and value forms of `latest.nip11` from `software` to `retention` (`core::doc::Nip11Check`, #742): a field with a conformance error is absent; a stated `null` stays. It writes the `docs` row on a change of `doc_norm` (#732), and also when the relay's `nip11` row with a document before it has a lower `rule_version`. The codes are those of the answer (`cors` from its headers); a row with no document has `[]` and 0. Hostile, race and restricted cases: a 1 MiB document of deep arrays writes `facts` once per version; two rounds that store one body at once give one `docs` key with equal `facts`; the `census` user inserts the new columns and `reader` reads them. Out of scope: the readers (#v05-store-nip11-facts), the 30166 tags (#739).

**Acceptance**
- [ ] `nip11::facts_with_document` (replay documents): a document with every field, one with `limitation.max_limit` as a string, and one with a `retention` entry `"time": null`: each `docs.facts` reads into the type with the stated keys only, `max_limit` absent and `time` `null`, `rule_version` 1; a second check of the same body writes no `docs` row
- [ ] `nip11::facts_follow_the_rules`: a relay whose `nip11` row and `docs` row have `rule_version` 0 (as written before this issue) gets its `docs` row written again at its next check, same `sha256` and `first_at`, with `facts` and version 1; `docs FINAL` holds one row
- [ ] `nip11::conformance_in_row`: one body served with and without `Access-Control-Allow-Origin` gives two `nip11` rows whose `conformance` differ only by `cors`, sorted, `rule_version` 1; an HTTP 404 gives `[]` and 0
- [ ] `schema::tables_match_data_md` passes with the two `checks` columns migrated and `docs` as `data.md` writes it; `list_equals_directory`, `every_column_names_a_codec`, `schema_md_is_fresh` and `rewriting_alter_is_declared_heavy` pass
