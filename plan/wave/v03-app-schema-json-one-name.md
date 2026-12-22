Title: schema json takes one document name, with no second spelling
Type: Task
Milestone: v0.3
Lane: app

**Goal.** `bigbrotr schema json <document>` names a document by its one name, the name of its `format` line.

**Context.** `docs/spec/cli.md#json-contract` ("A document has the name of what it holds"; `bigbrotr schema json <document>`), `#short-commands` (the row of `schema`). Today `schema_json` (`crates/bigbrotr/src/main.rs`) joins its words with dots, so `schema json config check` and `schema json config.check` both print the schema of `bigbrotr.config.check/1`: two spellings of one name. An unknown name lists "the commands with a document" by their words (`config check`). The list of the names with no argument, and the names `backups` and `keys`, belong to the issue that names the two list documents (plan #2291).

**Design.** `schema json` takes exactly one argument: the name of a document as its `format` line has it between `bigbrotr.` and `/1` (`status`, `status.disk`, `config.check`, `relay`). A second word is a usage error that names the dotted form. An unknown name exits 2 and lists the document names in the dotted form. The help of `schema` and its example use that form. Out of scope: the list with no argument; the names of the documents.

**Acceptance**
- [ ] `schema::json_takes_one_document_name`: `schema json status` and `schema json config.check` print their schemas, each with the `format` constant of its document
- [ ] `schema::json_refuses_command_words`: `schema json config check` exits 2 and names `schema json config.check`
- [ ] `schema::json_unknown_name_lists_documents`: `schema json nope` exits 2 and lists the names in the dotted form, `config.check` among them
