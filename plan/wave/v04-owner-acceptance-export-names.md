Title: Owner: the held-out scripts of the export and the import read the manifest and the files by the names of the vocabulary
Type: Task
Labels: needs-owner
Milestone: v0.4
Depends on: v03-store-schema-view-names, #691, #712

**Goal.** The scripts that check an export folder and its import read the keys of the manifest and the columns of the files as `docs/spec/data.md#export` names them.

**Context.** `docs/spec/api.md#names` (the rows of the manifest, of the views and of the files), `docs/spec/api.md#reference-analyses` (`T` is the first second after the day `cut.as_of`). `tests/acceptance/` is the owner's. On 2026-12-22 the scripts hold:

| Script and lines | Earlier name | Name |
|---|---|---|
| `v0.4-export.sh` 32, 33, 109, 111, 112 | `blake3`; `cut.ins_max`; `cut.as_of_ms` | no key; `cut.as_of`; no key |
| `v0.4-export.sh` 72 | `content_len ins deleted expired vanished` | `content_bytes insert_day deletion_requested expired vanish_requested` |
| `v0.4-export.sh` 73 | `relay_url method access src first_seen ins` | `url relay method access import_id first_seen insert_day` |
| `v0.4-export.sh` 74 | `canonical_url`, `alias_of_url` | `relay`, `alias_of` |
| `v0.4-roundtrip.sh` 39, 122; `v1.0-import.sh` 23, 90 | `T` from `cut.as_of_ms / 1000` | `T` from `cut.as_of`: `date -u -d "$as_of + 1 day" +%s` |
| `v0.4-roundtrip.sh` 45, 124, 125, 315 | `alias_of_url` of the relays file | `alias_of` |
| `v0.4-roundtrip.sh` 135 to 137 | `relay_url` of the checks files | `relay` |
| `v0.4-roundtrip.sh` 233, 236; `v1.0-import.sh` 124, 127, 141 | `relay_url` of `bb.sighting` | `relay` |
| `v0.4-roundtrip.sh` 239; `v1.0-import.sh` 131 | `deleted` of `bb.current_profile` | `deletion_requested` |

The lines that read a raw table (`bigbrotr.events`, `bigbrotr.sightings`: `content_len`, `src`, `ins`) do not change: a raw table keeps its storage names.

**Design.** One owner pull request, on the train of #712, after #691 has fixed the format: no script of this list runs before the export exists. The lines of A01 to A08 are those of `docs/spec/api.md#reference-analyses`, which the pull request of #v03-store-schema-view-names changes: copy them from there. Read each changed line once: the line numbers are those of 2026-12-22.

**Acceptance**
- [ ] `git grep -n -E "ins_max|blake3|as_of_ms|relay_url|alias_of_url|canonical_url|vanished" -- tests/acceptance/v0.4-export.sh tests/acceptance/v0.4-roundtrip.sh tests/acceptance/v1.0-import.sh` finds nothing, and `sh -n` passes on each changed script
- [ ] The reference analyses of the three scripts equal, line for line, those of `docs/spec/api.md#reference-analyses`
