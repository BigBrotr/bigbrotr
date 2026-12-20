Title: The v0.4 documents and the keep announcement of bigbrotr.status/1 are Rust types with committed schemas
Type: Feature
Labels: critical
Milestone: v0.4
Lane: core
Depends on: #552

Replaces: #681

**Goal.** `core::doc` has a Rust type for each document of v0.4, and `bigbrotr.status/1` gains `maintain.keep`, each with a generated JSON schema and a golden example, so that the query core, the CLI and later the API share one shape.

**Context.** The documents and their fields: `docs/spec/api.md#documents`, `#res-events` (`bigbrotr.events/1`), `#counts` (`bigbrotr.count/1`), `#res-author`, `#res-coverage`, `#res-stats`, `#pagination` (`items`, `next`, `plan`, `as_of`), `#cut` (the `cut` object and the one `cite` format), `#res-status` (`maintain.keep`: `{"month", "at_ms", "keep"}` while a removal is announced, else `null`; `docs/spec/config.md#keep`). v0.3 types: #552; `MaintainStatus` is in `crates/core/src/doc/status.rs`. `EventDoc` gains the marks (`deleted`, `expired`, `vanished`, `replaced`) of `docs/spec/data.md#current-state`. Settled and frozen documents keep a committed schema in `crates/core/schemas/<name>-<n>.json` that changes only by added keys. The golden examples are in `crates/core/tests/golden/`, checked by `examples_match_schemas` (`crates/core/tests/doc.rs`).

**Design.** One module per document under `crates/core/src/doc/`: `EventsDoc`, `CountDoc`, `AuthorDoc`, `CoverageDoc`, one type per statistics question of `docs/spec/api.md#res-stats` except `delay` (v0.5), `Page<T>`, `Cut` with `cite()`; `MaintainStatus.keep: Option<KeepNext>`, the month as `YYYY-MM`. Every count field that can be unknown is an `Option` with a reason, never 0 (`docs/spec/README.md#claims`). `bigbrotr schema json <name>` prints each schema. Out of scope: the v0.5 additions, filling the documents, who writes `maintain.keep` (#v04-app-keep-key).

**Acceptance**
- [ ] `examples_match_schemas` covers a golden example of each new document and a status example with a `keep` object; the examples of `docs/spec/api.md#res-status` and `docs/spec/cli.md#status` gain `"keep": null` (a `Spec change:` of this PR) and `status_of_cli_md` passes; each is valid against its schema, and a parse then print gives the same bytes
- [ ] `doc::cite_format`: `Cut::cite()` of the example cut of `docs/spec/api.md#cut` gives its `cite` line character for character, with and without `canon_removed`
- [ ] `schemas::frozen_documents_are_additive` and `schemas::committed_equals_generated` pass with the new schemas and `status-1.json` committed in `crates/core/schemas/`
- [ ] `doc::unknown_is_never_zero`: every count field of `AuthorDoc`, `CoverageDoc` and the stats documents that the spec allows to be unknown serializes as `null` with a reason, never `0`
- [ ] Part of `docs/EXIT.md#v0.4` row 7: Coverage and statistics
