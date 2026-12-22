Title: Owner: the held-out scripts of v0.3 read the views and the documents by the names of the vocabulary
Type: Task
Labels: needs-owner
Milestone: v0.3
Depends on: v03-store-schema-view-names, v03-app-documents-named-for-things, v03-core-document-names

**Goal.** The scripts of `tests/acceptance/` read each view column and each document key by its one name, in the pull request train that renames it.

**Context.** `docs/spec/api.md#names` (each earlier name with its issue), `docs/spec/README.md#no-trail`: no earlier name stays as a second one, so a script that reads one fails. `tests/acceptance/` is the owner's. On 2026-12-22 the scripts hold:

| Script and lines | Earlier name | Goes with |
|---|---|---|
| `v0.3-install.sh` 136 to 138 | `relay_url`, `src` of `bb.sightings_of`, and `(.[2] \| tostring) == "0"` for this installation | #v03-store-schema-view-names |
| `v1.0-upgrade.sh` 11, 72, 74 | `src = 0` on the raw table `sightings` | nothing: a raw table keeps its storage name |
| `v1.0-upgrade.sh` 26 to 30, 83 to 88 | the view column `ins` and `ins <= $cut` | #v03-store-schema-view-names |
| `v1.0-upgrade.sh` 14, 81, 82 | `epoch.ins` of `BACKUP.json`, a day number | #v03-app-documents-named-for-things |
| `v0.3-restore.sh` 89, 90 | `bigbrotr.backup.list/1` in a comment | #v03-app-documents-named-for-things |
| `v0.9-relay.sh` 10 | `marks.deleted`, `.vanished` in a comment | #v03-core-document-names |

**Design.** One owner pull request per issue, on the train of that issue, so no commit of `dev` has a script and a binary that disagree:

- With the views: `relay_url` becomes `relay`, `src` becomes `import_id`, and the test for this installation becomes `.[2] == null`; in `v1.0-upgrade.sh` the column is `insert_day`, and the comparison is `insert_day <= toDate($cut)` while `$cut` is a day number.
- With the documents: `.epoch.insert_day` is a date (`grep -qxE '[0-9]{4}-[0-9]{2}-[0-9]{2}'`), and the comparison of the views becomes `insert_day <= '$cut'`; the comment names `bigbrotr.backups/1`; the comment of `v0.9-relay.sh` names `marks.deletion_requested` and `.vanish_requested`.

Read each changed line once: the line numbers are those of 2026-12-22.

**Acceptance**
- [ ] `git grep -n -E "relay_url|[^a-z_]src[^a-z_=]|epoch\.ins[^e]|backup\.list|marks\.deleted" -- tests/acceptance/v0.3-install.sh tests/acceptance/v0.3-restore.sh tests/acceptance/v0.9-relay.sh tests/acceptance/v1.0-upgrade.sh` finds only the three raw-table lines, and `sh -n` passes on each changed script
