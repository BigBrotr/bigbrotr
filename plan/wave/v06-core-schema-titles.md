Title: Every field of every document has a description and a title: the label for people is written once, in the schema
Type: Feature
Labels: critical
Milestone: v0.6
Lane: core, serve
Depends on: #789, #791

**Goal.** A person reads one label for a number on a page and in a column head, an agent gets the meaning of each field with its shape, and a researcher finds every field in one generated page.

**Context.** `docs/spec/api.md#openapi`, `docs/spec/README.md#vocabulary` (rule 13), `DECISIONS.md`. The SQL side has the rule "every view and column has a `COMMENT`"; the JSON side has none, and the label of a field lives in each renderer and template. The schemas come from `schemars` on `crates/core/src/doc/`; `openapi.json` reuses them (#789). The route marks: #791.

**Design.** Each field of each document type carries its `description` (the doc comment) and its `title` (`#[schemars(title = "…")]`, the label of the vocabulary). A closed list says `open` or `closed` in its schema description. `core::doc::label(document, path)` reads a title; the text renderers of the CLI take their column heads from it. A CSV header is the field names, not the titles. Each route annotation names its example (a golden file), its problem types and its access as a `bearer` requirement. A gate test fails on a property or a parameter with no `title` or no `description`. The page "Data dictionary" of the documentation is generated from the same schemas (one table per document: path, type, title, description) and from `bigbrotr schema docs` for the views. The committed schemas change by additions only. Ordinary cases: a nested object; a map with open keys (`missing`). Out of scope: the templates of the pages (the web plan reads `label`).

**Acceptance**
- [ ] `schema::every_field_has_title_and_description`: for every document of `bigbrotr schema json`, and every parameter of `openapi.json`, no property lacks either
- [ ] `schema::labels_in_one_place`: the column heads of `relay list`, `coverage --by month` and `stats events` equal the titles of their fields, and the header of `relay list --format csv` equals the field names
- [ ] `openapi::operations_are_complete`: every operation has a summary, one example that validates against its response schema, its problem types and its access; a route marked `ops` in the router requires `bearer` with the scope `ops`, and a `public` one names it as optional
- [ ] `schema::lists_say_open_or_closed`: every enumeration of every schema says one of the two words, and the presence words, the levels and the methods are `closed`
- [ ] `docs::data_dictionary_is_complete`: `docs/guide/check` exits 0 with the page "Data dictionary", which has one row per property of every document and per column of every `bb.*` view
