Title: The documents of backup list and key show are bigbrotr.backups/1 and bigbrotr.keys/1: a document has the name of what it holds
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store-ops, app

**Goal.** A rename of a command never renames a data contract: the two list documents that were named after command words take the name of the thing.

**Context.** `docs/spec/api.md#documents` ("A document has the name of what it holds": a thing or a list; a part of a family; the report of an action), `#names`, `DECISIONS.md` (the row of the same sentence). Today `bigbrotr backup list --json` prints `bigbrotr.backup.list/1` (committed schema `crates/store/schemas/backup.list-1.json`) and `bigbrotr key show --json` prints `bigbrotr.key.show/1` (`crates/bigbrotr/src/doc.rs`). `bigbrotr schema json` takes a document name. The parts of `status` are `bigbrotr.status.<part>/1`, a family, in their own issue.

**Design.** `bigbrotr.backups/1`: the type, its `format` word, the schema file `backups-1.json` (the earlier file is deleted), the golden file, `docs/spec/cli.md#backup` and `docs/spec/deploy.md#backup`. `bigbrotr.keys/1`: the same for `key show`. `schema json backups` and `schema json keys` print the schemas; `schema json` with no argument lists every document name; an earlier name is refused as any unknown name. The reports of actions keep their names (`backup.run`, `key.new`, `key.import`, `config.check`). A held-out script of `tests/acceptance/` that reads either name is the owner's: this issue names the exact line in a comment for the owner. Ordinary cases: no backup target (the document of `backup list` is a page with no item); no key file yet. Out of scope: `status` and its parts.

**Acceptance**
- [ ] `doc::lists_are_named_for_things`: `backup list --json` and `key show --json` start with `"format": "bigbrotr.backups/1"` and `"bigbrotr.keys/1"`, and each validates against the schema that `schema json` prints for that name
- [ ] `schema::json_lists_every_name`: `bigbrotr schema json` with no argument prints one line per document name, `backups` and `keys` among them, and `schema json backup.list` exits 2
- [ ] The committed schema `crates/store/schemas/backups-1.json` equals the generated one, and no file of the repository holds `backup.list-1.json`, `bigbrotr.backup.list/1` or `bigbrotr.key.show/1`
