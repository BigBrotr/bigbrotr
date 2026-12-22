Title: The base bb.* views take the names and types of the documents, NULL for no value, and bb.help lists every view
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store-schema, store
Locks: docs

**Goal.** A reader who learned a name from a document writes it in SQL: the views of v0.3 have `relay`, `insert_day`, `import_id` and NULL where a document has `null`, and the database describes its own views.

**Context.** `docs/spec/data.md#views` (the table of views; the rules "Names and types", "No sentinel", "The views of today"), `docs/spec/api.md#sql-views` (the same two rules; `bb.help`), `#names`. The schema file `migrations/clickhouse/0001_record.sql` holds 15 views with `relay_url`, `ins` and `done_ins` as day numbers, `src`, `tbl`, a registry number under the name `relay` in `bb.session`, `ended` of an open session as 1970 and `state` as an empty string. `store::lookup` reads the views; `docs/guide/sql-recipes.md` and `migrations/clickhouse/SCHEMA.md` name the columns.

**Design.** The schema file is edited in place (`docs/spec/data.md#fold`): each view gives the columns of the table of `data.md#views`: `relay` (the canonical URL), `relay_id`, `url`, `alias_of`, `insert_day` (`toDate(ins)`), `import_id` (`nullIf(src, 0)`), `change`, `deletion_requested`, `vanish_requested`, `table`, `as_of`; NULL for the columns of "No sentinel"; `bb.sample` becomes `bb.spot_check`. `bb.help` is a view over one list of the schema file (one row per view: `family`, `parameters`, `answers`, `cost`, `example`), the list that `bigbrotr schema docs` renders. The same pull request changes the four definitions of `data.md#views`, the recipes of `api.md#sql-recipes` and of the guide, `SCHEMA.md`, and the reads of `store::lookup`. The raw tables keep their columns. Ordinary cases: an open session; a URL with no log row; a sighting of an import; a lookup view with no match. Out of scope: the statistics views (#692); the documents.

**Acceptance**
- [ ] `schema::views_have_vocabulary_names`: the columns and types of each base view in `system.columns` and by `DESCRIBE` of each lookup view equal the table of `docs/spec/data.md#views`
- [ ] `schema::no_sentinel`: on a fixture with an open session, a URL with no log row and a sighting of this installation, `ended`, `state` and `import_id` are NULL, and `insert_day <= '2026-12-01'` selects by date with no cast
- [ ] `schema::help_lists_every_view`: `bb.help` has one row per view of `bb` and no other, and the `example` of each row runs as `reader`
- [ ] The recipes of the guide run with the new names, `SCHEMA.md` is fresh, and `bigbrotr event <id> --json` and `relay show <url> --json` print the same documents as before the change
