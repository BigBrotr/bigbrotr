Title: export --public writes a folder that may leave the machine: no secret path, no content of a marked event, no event of a withheld kind
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data-io
Depends on: #712

**Goal.** An operator gives an export folder to a stranger and gives no more than `public` mode serves to an anonymous reader.

**Context.** `docs/spec/data.md#export` ("`export --public`", `left_out`, `access_mode`), `docs/spec/api.md#export` (the row "Public"), `docs/spec/README.md#vocabulary` (withheld kinds: the encrypted and the restricted kinds, 14). The complete folder of #712 holds the URL of each relay with `secret_path` (`docs/spec/census.md#url-rules`, R11: "never published"), the content of events that their author asked to delete, and every event of the withheld kinds. `import` counts a row without content as "not verifiable" (`docs/spec/data.md#import`).

**Design.** `jobs::io::export` takes `public`. With it: a relay with `secret_path` is written with its path as `/…` in the `relays` file and in every file that names it; an event with `deletion_requested`, `vanish_requested` or `expired` has `content`, `tags` and `sig` NULL and keeps its `level`, and is left out of a JSONL folder; no event and no sighting of a withheld kind is written; the files of `stats/` are those of the complete folder. The manifest has `"access_mode": "public"` and `left_out {secret_paths, marked_events, withheld_kinds, withheld_events}`; without the flag `"access_mode": "private"` and the counts of what a public folder would leave out, and the plan prints the line of `docs/spec/cli.md#export` that names the flag. Ordinary cases: no secret path; a filter whose kinds are all withheld (an empty folder with its manifest); two public exports of one cut are byte-identical. Out of scope: serving a folder over HTTP.

**Acceptance**
- [ ] `export::public_leaves_out`: a public export of a fixture with a secret path, a deleted event, a kind 4 event and a kind 30078 event holds none of the four as text in any file, and `left_out` counts each
- [ ] `export::public_keeps_counts`: the files of `stats/` of the public folder equal those of the complete folder of the same cut
- [ ] `export::private_plan_names_public`: the plan of an export without the flag prints the number of secret paths and marked events and the flag; `--dry-run` writes no file
- [ ] `import::public_folder`: a public folder imports with its marked events counted "not verifiable", exit 0, and no row of a withheld kind
