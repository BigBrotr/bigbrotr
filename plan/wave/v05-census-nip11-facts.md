Title: The nip11 check stores the fields it extracted with the document, and its conformance errors with their rule version in its row
Type: Feature
Labels: critical
Milestone: v0.5
Lane: census, store, store-schema
Depends on: #732, #728

**Goal.** Each `docs` row holds the extracted fields (`facts`) under the newest rules, and each `nip11` row its conformance codes and rule version, so no reader parses again.

**Context.** `docs/spec/census.md#checks` (row `nip11`, the rules v1), `docs/spec/census.md#check-result` (`docs`), `docs/spec/data.md#census-tables`, `DECISIONS.md` "The census extracts NIP-11 once". #732 builds the check, `census::nip11::extract` and the `docs` row on change, but no column held the results (review of PR #2216). Writer: `crates/store/src/writer/census.rs`.

**Design.** One ClickHouse migration after #728, declared `online`: `ADD COLUMN IF NOT EXISTS` of `checks.conformance` and `checks.rule_version`; `docs` comes from #728 as `data.md` writes it (comment on #728). `facts` has the keys and value forms of `latest.nip11` from `software` to `retention` (`core::doc::Nip11Check`, #742): a field with a conformance error is absent; a stated `null` stays. The census writes a `docs` row on a change of `doc_norm` (#732). When the relay's `nip11` row with a document before it has a lower `rule_version`, it writes the `docs` row named there again, with the facts of its `body`. Each write of a stored sha256 keeps its `first_at`. The codes are those of the answer (`cors` from its headers); a row with no document has `[]` and 0. Hostile, race and restricted cases: a 1 MiB document of deep arrays writes `facts` once per version; two rounds that store one body at once give one `docs` key; `census` inserts the new columns, `reader` reads them. Out of scope: the readers (#v05-store-nip11-facts), the 30166 tags (#739).

**Acceptance**
- [ ] `nip11::facts_with_document` (replay documents): a document with every field, one with a string `limitation.max_limit`, one with a `retention` entry `"time": null`: each `docs.facts` reads into the type with the stated keys only, `max_limit` absent and `time` `null`, `rule_version` 1; a second check of the same body writes no `docs` row, and a second relay with it keeps `first_at`
- [ ] `nip11::facts_follow_the_rules`: a relay whose `nip11` and `docs` rows have `rule_version` 0 (written before this issue), and one with the volatile document: the next check writes the `docs` row again, same `sha256` and `first_at`, with `facts` and version 1; `docs FINAL` holds one row each
- [ ] `nip11::conformance_in_row`: one body served with and without `Access-Control-Allow-Origin` gives two `nip11` rows whose `conformance` differ only by `cors`, sorted, `rule_version` 1; an HTTP 404 gives `[]` and 0
- [ ] `schema::tables_match_data_md` passes with the two `checks` columns migrated and `docs` as `data.md` writes it; `list_equals_directory`, `every_column_names_a_codec`, `schema_md_is_fresh` and `rewriting_alter_is_declared_heavy` pass
