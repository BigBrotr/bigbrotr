Title: backup run, backup list, restore and BACKUP.json have committed schemas that only gain keys
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store-ops

Replaces: #1222

**Goal.** `bigbrotr.backup.run/1`, `bigbrotr.backup.list/1`, `bigbrotr.restore/1` and `bigbrotr.backup/1` (`BACKUP.json`) are settled documents with committed schemas, because the held-out script of `docs/EXIT.md#v0.3` row 5 reads them.

**Context.** #1222. `docs/spec/api.md#documents`, "Committed schemas": a document is settled from the release whose held-out exit script reads it, and its schema is committed in the crate of its type. `tests/acceptance/v0.3-restore.sh` reads `format`, `ok` and `id` of `backup run --json`, `items[].id` of `backup list --json`, `format` and `orphans_removed` of `restore --json`, and `format`, `tables[]` (`table`, `partition`, `rows`), `postgres[]` (`table`, `rows`) and `epoch.ins` of `BACKUP.json`. The types: `backup::RunDoc`, `backup::list::ListDoc`, `backup::manifest::Manifest`, `restore::RestoreDoc`; `OpsCmd::DOCUMENTS` lists all but the manifest. The schema tests: `crates/bigbrotr/tests/schemas.rs`; the validator: `schema_errors` of `crates/store/tests/ops/` (`doctor::json_matches_schema`). `ROADMAP.md` gives the four files the lane path of `store-ops` (this plan PR).

**Design.** `OpsCmd::DOCUMENTS` lists `backup` (`manifest::Manifest`). The four files `crates/store/schemas/backup.run-1.json`, `backup.list-1.json`, `restore-1.json` and `backup-1.json` are what `bigbrotr schema json` prints. Out of scope: `sql` (#v03-store-sql-schema), `init` (#v03-app-init-probe-schema), every other document (#823, v0.7).

**Acceptance**
- [ ] `ls crates/store/schemas/` lists the four files, and `schemas::committed_equals_printed` and `schemas::frozen_documents_are_additive` pass with them
- [ ] `backup::json_matches_schema`: the documents of `backup run --json`, `backup list --json` and `restore --json` of one backup and restore, and the `BACKUP.json` of that backup, each validate against its committed file with no key beyond it
- [ ] `backup::schemas_hold_the_read_keys` (oracle: the keys that `tests/acceptance/v0.3-restore.sh` reads, listed by hand in the test): each committed schema has each of its keys with its type
