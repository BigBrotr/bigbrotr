Title: Every field of every document has a title and a description in its schema, and every operation an example, its problems and its access
Type: Feature
Labels: critical
Milestone: v0.6
Lane: core, serve
Depends on: #789

**Goal.** A person reads one label for a number on a page, in a column head and in a CSV header, and an agent that reads only `openapi.json` gets the meaning of each field with its shape.

**Context.** `docs/spec/api.md#openapi` ("Every field says what it is, and how a person reads it"), `docs/spec/README.md#vocabulary` (rule 13; the column Label of the terms), `DECISIONS.md` (the row of the `title`). The SQL side has the rule "every view and column has a `COMMENT`"; the JSON side has none: the committed `crates/core/schemas/event-1.json` has properties with no description, and the label of a field lives in each renderer and template. The schemas come from `schemars` on the types of `crates/core/src/doc/`; `openapi.json` reuses them (#789).

**Design.** Each field of each document type carries its `description` (the doc comment: what it is, its unit or closed values, when it is `null`) and its `title` (`#[schemars(title = "…")]`, the label of the vocabulary). A closed list says `open` or `closed` in its schema description. `core::doc::label(document, path)` reads a title; the text renderers of the CLI take their column heads from it, and the CSV writer its header. Each route annotation names its example (a golden file), its problem types and its access (`public`, `read`, `ops`) as a `bearer` requirement. A gate test fails on a property or a parameter with no `title` or no `description`. The committed schemas change by additions only. Ordinary cases: a nested object; an array item; a map with open keys (`missing`); a field whose label is its name. Out of scope: the templates of the pages (the web plan reads `label`).

**Acceptance**
- [ ] `schema::every_field_has_title_and_description`: for every document of `bigbrotr schema json`, and every parameter of `openapi.json`, no property lacks either; a description holds no "v0." and no path of the repository
- [ ] `schema::labels_in_one_place`: the column heads of `relay list`, `coverage --by month` and `stats events`, and the CSV header of the relay list, equal the titles of their fields
- [ ] `openapi::operations_are_complete`: every operation has a summary, one example that validates against its response schema, its problem types and its access; a route marked `ops` in the router has the scope `ops`
- [ ] `schema::lists_say_open_or_closed`: every enumeration of every schema says one of the two words, and the presence words, the levels and the methods are `closed`
