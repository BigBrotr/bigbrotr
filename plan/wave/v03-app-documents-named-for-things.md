Title: The documents of backup list and key show are bigbrotr.backups/1 and bigbrotr.keys/1: a document has the name of what it holds
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store-ops, app

**Goal.** A rename of a command never renames a data contract, and the operator's documents write a time and a day as every other document does.

**Context.** `docs/spec/api.md#documents` ("A document has the name of what it holds": a thing or a list; a part of a family; the report of an action), `#names` (the rows of this issue), `docs/spec/README.md#vocabulary` ("local instant", "insert day"), `DECISIONS.md` (the row of the same sentence). Today `bigbrotr backup list --json` prints `bigbrotr.backup.list/1` (committed schema `crates/store/schemas/backup.list-1.json`) and `bigbrotr key show --json` prints `bigbrotr.key.show/1` (`crates/bigbrotr/src/doc.rs`). `bigbrotr.doctor/1` writes `last_ok_at`, `last_failure_at` and `snapshot_at` as RFC 3339 text, and `BACKUP.json` (`bigbrotr.backup/1`) writes `epoch.ins`, a day number. The parts of `status` are a family, in their own issue.

**Design.** `bigbrotr.backups/1`: the type, its `format` word, the schema file `backups-1.json` (the earlier file is deleted; `ROADMAP.md` has both paths in the lane), the golden file, `docs/spec/cli.md#backup` and `docs/spec/deploy.md#backup`. `bigbrotr.keys/1`: the same for `key show`. `doctor/1`: `last_ok_ms`, `last_failure_ms`, `snapshot_ms`, integers. `backup/1`: `epoch.insert_day`, a date; `restore` reads it. `schema json backups` and `schema json keys` print the schemas; `schema json` with no argument lists every document name; an earlier name is refused as any unknown name. The reports of actions keep their names (`backup.run`, `key.new`, `key.import`, `config.check`, `maintain.rebuild`, `relay.probe`). The lines of the held-out scripts are the owner's (#v03-owner-acceptance-document-names). Ordinary cases: no backup target (the document of `backup list` is a page with no item); no key file yet; a backup made before this change (no installation keeps one: `docs/spec/README.md#no-trail`). Out of scope: `status` and its parts.

**Acceptance**
- [ ] `doc::lists_are_named_for_things`: `backup list --json` and `key show --json` start with `"format": "bigbrotr.backups/1"` and `"bigbrotr.keys/1"`, and each validates against the schema that `schema json` prints for that name
- [ ] `schema::json_lists_every_name`: `bigbrotr schema json` with no argument prints one line per document name, `backups` and `keys` among them, and `schema json backup.list` exits 2
- [ ] The committed schema `crates/store/schemas/backups-1.json` equals the generated one, and no file of `crates/` or `docs/` holds `backup.list-1.json`, `bigbrotr.backup.list/1` or `bigbrotr.key.show/1`
- [ ] `ops::times_and_days_of_the_vocabulary` (real engines): `doctor --json` has the three `*_ms` integers, `BACKUP.json` of a new backup has `epoch.insert_day` as a date, and `restore` of that backup passes
