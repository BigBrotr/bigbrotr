Title: The base bb.* views take the names and types of the documents, NULL for no value, and bb.help lists every view
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store-schema, store
Locks: docs
Depends on: #1005

**Goal.** A reader who learned a name from a document writes it in SQL: the views of v0.3 have `relay`, `insert_day`, `import_id` and NULL where a document has `null`, and the database describes its own views.

**Context.** `docs/spec/data.md#views` (the table of views; the rules "Names and types", "No sentinel", "The views of today"), `docs/spec/api.md#sql-views` (the same two rules; `bb.help`), `#names`. The schema file of ClickHouse (one file per engine after #1005, `docs/spec/data.md#fold`) holds 15 views with `relay_url`, `ins` and `done_ins` as day numbers, `src`, `content_len`, `n`, `tbl`, a registry number under the name `relay`, and 1970 or an empty string for no value.

**Design.** The schema file is edited in place: each view gives the columns of the table of `data.md#views`: `relay` (the canonical URL), `relay_id`, `url`, `alias_of`, `insert_day` (`toDate(ins)`), `import_id` (`nullIf(src, 0)`), `content_bytes`, `change`, `gone_events`, `deletion_requested`, `vanish_requested`, `table_name`, `as_of`; NULL for the columns of "No sentinel" (`tags` is never NULL: at `meta` it holds what the level keeps); `bb.sample` becomes `bb.spot_check`. `bb.help` is a view over one list of the schema file (one row per view), the list that `bigbrotr schema docs` renders. The same pull request changes the four definitions of `data.md#views`, the recipes and the reference analyses of `api.md` (`#sql-recipes`, `#reference-analyses`) and of the guide with their "Earlier names" lines, `SCHEMA.md` and the reads of `store::lookup`, and takes its rows out of `api.md#names`. The raw tables keep their columns. The lines of the held-out scripts that read a view are the owner's (#v03-owner-acceptance-document-names). Ordinary cases: an open session; a URL with no log row; a sighting of an import. Out of scope: the statistics views (#692); the documents.

**Acceptance**
- [ ] `schema::views_have_vocabulary_names`: the columns and types of each base view in `system.columns` and by `DESCRIBE` of each lookup view equal the table of `docs/spec/data.md#views`, and no column has a name that DuckDB reserves
- [ ] `schema::no_sentinel`: on a fixture with an open session, a URL with no log row and a sighting of this installation, `ended`, `state` and `import_id` are NULL, and `insert_day <= '2026-12-01'` selects by date with no cast
- [ ] `schema::help_lists_every_view`: `bb.help` has one row per view of `bb` and no other, and the `example` of each row runs as `reader`
- [ ] The recipes of the guide run with the new names, `SCHEMA.md` is fresh, and `bigbrotr event <id> --json` and `relay show <url> --json` print the same documents as before the change
