Title: bigbrotr.sql/1 has a committed schema that only gains keys
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store
Depends on: #677

Replaces: #1222

**Goal.** `crates/store/schemas/sql-1.json` holds the schema of `bigbrotr.sql/1`, a settled document that may only gain keys, because the held-out script of `docs/EXIT.md#v0.3` row 4 reads it.

**Context.** #1222. `docs/spec/api.md#documents`, "Committed schemas": a document is settled from the release whose held-out exit script reads it, and its schema is committed in the crate of its type. `tests/acceptance/v0.3-install.sh` reads `format` and `items` of `bigbrotr sql ... --json`; `docs/spec/cli.md#sql` gives the document `{"format", "ok", "items", "next"}`. The type `SqlDoc` and its entry for `bigbrotr schema json sql` come with #677 (`crates/store/src/sql.rs`). The schema tests: `crates/bigbrotr/tests/schemas.rs`.

**Design.** The committed file is what `bigbrotr schema json sql` prints; a later change of `SqlDoc` changes it in the same PR, adding keys only. Out of scope: the other documents of #1222 (#v03-ops-doc-schemas, #v03-app-init-probe-schema).

**Acceptance**
- [ ] `crates/store/schemas/sql-1.json` exists, and `schemas::committed_equals_printed` and `schemas::frozen_documents_are_additive` pass with it
- [ ] `sql::schema_holds_the_read_keys` (oracle: the keys of `docs/spec/cli.md#sql` and of `v0.3-install.sh`, listed by hand in the test): `format` (`bigbrotr.sql/1`), `ok`, `items` and `next`, each with its type
- [ ] `sql::document_keys_are_the_schema`: the keys of the `--json` documents of a 3-row query, of a query with no row and of `--out x.parquet` are each a subset of the `properties` of `sql-1.json` that holds every key of its `required`, `format` first, then `ok`; together they use every property
