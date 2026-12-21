Title: The nip11 check stores the fields it extracted with the document, and its conformance errors with their rule version in its row
Type: Feature
Labels: critical
Milestone: v0.5
Lane: census, store, store-schema
Depends on: #732, #728

**Goal.** Each NIP-11 document in `docs` holds the fields that the census extracted (`facts`), and each `nip11` row its conformance codes and rule version, so a reader takes them from storage and parses nothing again.

**Context.** `docs/spec/census.md#checks` (row `nip11`; "NIP-11 fields used elsewhere"; the rules v1 with `cors`), `docs/spec/census.md#check-result` (`conformance`, `rule_version`, `docs.facts`), `docs/spec/data.md#census-tables` (the DDL of this plan), `DECISIONS.md` "The census extracts NIP-11 once". #732 builds the check, `census::nip11::extract` and the `docs` row on change, but no column held the extracted fields, the codes or the version, so `latest.nip11` could not be filled (found from the review of PR #2216). `store` cannot call the census parser. The census writer: `crates/store/src/writer/census.rs` (`CheckRow`).

**Design.** One numbered ClickHouse migration after the one of #728, declared `online`: `ADD COLUMN IF NOT EXISTS` of `checks.conformance`, `checks.rule_version` and `docs.facts` as `data.md` writes them (#728 may already create `docs` with `facts`). `CheckRow` and the `docs` row gain the columns. The census writes the `Facts` of #732 with the key names and value forms of `latest.nip11` from `software` to `retention` (`core::doc::Nip11Check`, #742): a field with a conformance error is absent, a stated `null` in `retention` stays. The codes are those of the answer: `cors` from its headers, the others from the body; a `nip11` row with no document has `[]` and 0. Hostile, race and restricted cases: a 1 MiB document of deep arrays and long strings writes its `facts` once, with its `docs` row, never per check; two rounds that store one body at once give one `docs` key with equal `facts`; the `census` user inserts the new columns and `reader` reads them. Out of scope: the readers (#v05-store-nip11-facts), the 30166 tags (#739).

**Acceptance**
- [ ] `nip11::facts_with_document` (replay documents): a document with every field, one with `limitation.max_limit` as a string, and one with a `retention` entry `"time": null`: each `docs.facts` reads into the type with the stated keys only, `max_limit` absent and `time` `null`; a second check of the same body writes no `docs` row
- [ ] `nip11::conformance_in_row`: one body served with and without `Access-Control-Allow-Origin` gives two `nip11` rows whose `conformance` differ only by `cors`, sorted, `rule_version` 1; an HTTP 404 gives `[]` and 0
- [ ] `schema::tables_match_data_md` passes with `checks.conformance`, `checks.rule_version` and `docs.facts` migrated; `list_equals_directory`, `every_column_names_a_codec`, `schema_md_is_fresh` and `rewriting_alter_is_declared_heavy` pass
