Title: import takes one path and finds its form, export takes --month and prints both ends of its range, and a path outside the install folder is named
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data-io
Depends on: #2005, #712

**Goal.** `bigbrotr import <path>` and `bigbrotr export --month 2027-05 --out <dir>` do what a person means, and a path that the container cannot see is refused with the way to open it.

**Context.** `docs/spec/cli.md#import` (one command, the table by path, the refusal of a path outside the install folder, the `stop` line), `#export` (`--month`, both ends of a range included, the plan line), `#output` (the `stop` line of a long command), `#rules` (one name for one thing). #2005 builds the import of both forms, #712 the export. In the plan before, the form was a word of the command (`import export <dir>`, `import jsonl <file>`), an export of May was `--since 2027-05-01 --until 2027-06-01`, which holds the first day of June.

**Design.** `import` has one positional path and no form word: a folder with a `MANIFEST.json` is an export folder, Parquet or JSONL (its sightings files are read); a regular file is JSONL, plain or `.zst`, and needs `--source`; a folder with no manifest, `--source` with a folder, or a file with no `--source` exits 2 with a text that names both forms. `export` takes `--month` beside `--since` and `--until`, by the parsers of `stats`; its plan line prints the first and the last day with `both days included`. A path argument of either command that is not under the working folder or the backup mount exits 2 with the text of `cli.md#import` and the `compose.override.yaml` line. The plan of each prints its `stop` line. The report key `import` becomes `import_id`. No old form word stays. Out of scope: the formats, the import writer.

**Acceptance**
- [ ] `import::form_from_path`: a folder with a manifest imports as an export folder, a `.jsonl.zst` file with `--source x` as JSONL; a folder with no manifest, a file with no `--source` and `import export <dir>` each exit 2 with the text that names both forms
- [ ] `export::month_is_both_ends`: `--month 2027-05` exports the events of `created_at` from 2027-05-01 00:00:00 to 2027-05-31 23:59:59 UTC and none of June; the plan prints `2027-05-01 → 2027-05-31 (UTC), both days included`
- [ ] `io::path_outside_the_install_folder`: `export --out /mnt/other/x` and `import /mnt/other/x` in the `cli` service exit 2 with the rule and the override line; nothing is written
- [ ] `io::plans_say_stop`: the plan of `import` prints `stop      safe: …` and the plan of `export` its `stop` line, as the examples of `cli.md`
