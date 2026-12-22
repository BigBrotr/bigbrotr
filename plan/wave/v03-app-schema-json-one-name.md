Title: schema json takes one document name, with no second spelling, and lists the names with no argument
Type: Task
Milestone: v0.3
Lane: app
Locks: docs

**Goal.** `bigbrotr schema json <document>` names a document by its one name, the name of its `format` line, and the documentation site is built from that form.

**Context.** `docs/spec/cli.md#json-contract` ("A document has the name of what it holds"; `bigbrotr schema json <document>`), `#short-commands` (the row of `schema`). Today `schema_json` (`crates/bigbrotr/src/main.rs`) joins its words with dots, so `schema json config check` and `schema json config.check` both print the schema of `bigbrotr.config.check/1`: two spellings of one name. The site depends on the old form: `documents` and `reference_schemas` of `docs/guide/guide.py` ask `schema json _`, expect the text `the commands with a document: `, and call `schema json` with each name split into words; `docs/guide/index.md` shows the command. The names `backups` and `keys` belong to the issue that names the two list documents (plan #2291).

**Design.** `schema json` takes at most one argument: the name of a document as its `format` line has it between `bigbrotr.` and `/1` (`status`, `status.disk`, `config.check`, `relay`). With no argument it prints the names, one per line. A second word is a usage error that names the dotted form. An unknown name exits 2 and lists the names. The same pull request changes `docs/guide/guide.py` (it reads the list with no argument and calls `schema json <name>`), its test, the example of `index.md` and the help of `schema`. Out of scope: the names of the documents.

**Acceptance**
- [ ] `schema::json_takes_one_document_name`: `schema json status` and `schema json config.check` print their schemas, each with the `format` constant of its document; `schema json` with no argument prints the names
- [ ] `schema::json_refuses_command_words`: `schema json config check` exits 2 and names `schema json config.check`; `schema json nope` exits 2 and lists the names
- [ ] `docs/guide/build` makes one section and one file of `schemas/` for each document, and `docs/guide/check` passes
