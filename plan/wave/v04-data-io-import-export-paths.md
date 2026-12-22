Title: import takes one path and finds its form, export takes --month and prints both ends of its range, and a path outside the install folder is named
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data-io
Depends on: #2005, #712

**Goal.** `bigbrotr import <path>` and `bigbrotr export --month 2027-05` do what a person means; a path that the container cannot see is refused with the way to open it.

**Context.** `docs/spec/cli.md#import` (the table by path), `#export` (`--month`, both ends of a range included), `#output` (the `stop` line), `#rules` (the path rule; `import` takes no `-`). #2005 builds the import, #712 the export. Before, the form was a word (`import export <dir>`, `import jsonl <file>`), and an export of May held the first day of June.

**Design.** `import` has one positional path and no form word: a folder with a `MANIFEST.json` is an export folder, Parquet or JSONL; a regular file is JSONL and needs `--source`; a folder with no manifest, `--source` with a folder, or a file with no `--source` exits 2 with a text that names both forms. A file whose first line is no JSON object exits 2 with the same text, with no import number and no file in `rejects/`; an empty file reads 0 events and exits 0. `export` takes `--month` beside `--since` and `--until`; its plan prints the first and the last day with `both days included`. A path of either command exits 2, with the text of `cli.md#rules` and the `compose.override.yaml` line, when its folder does not exist in the container, lies on the root file system of the container (the `st_dev` of `/`), or is a link whose target is outside. Each plan prints its `stop` line; the report key is `import_id`.

**Acceptance**
- [ ] `import::form_from_path`: a folder with a manifest imports as an export folder, a `.jsonl.zst` file with `--source x` as JSONL; a folder with no manifest, a file with no `--source`, a file that is no JSONL and `import export <dir>` each exit 2 with the text that names both forms; an empty file exits 0 with 0 read
- [ ] `export::month_is_both_ends`: `--month 2027-05` exports the events of May (UTC) and none of June; the plan prints `2027-05-01 → 2027-05-31 (UTC), both days included`
- [ ] `io::path_outside_the_install_folder`: `export --out /mnt/other/x`, `import /mnt/other/x` and a link of the install folder to `/mnt/other` exit 2 in the `cli` service with the rule and the override line, and nothing is written; with `/mnt/other` mounted into the `cli` service both commands run
- [ ] `io::plans_say_stop`: the plans of `import` and `export` print their `stop` lines, as the examples of `cli.md`
