Title: import and export refuse a path that would go with the container, export takes --month, and both plans say what a stop does
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data-io
Depends on: #2005, #712

**Goal.** No export is written to a place that ends with the command, and `bigbrotr export --month 2027-05` is the month of May.

**Context.** `docs/spec/cli.md#import` ("Which path": the rule and its text), `#export` (`--month`, both ends of a range included), `#output` (the `stop` line). #2005 builds `import <path>`, #712 the export. The `cli` service runs with `--rm`, a read-only root and a tmpfs on `/tmp` (`docs/spec/deploy.md#compose-yaml`): an export to `/tmp/may` would end with exit 0 and be gone. `.env` names the Compose files, and only `config env` adds `compose.override.yaml` to them (`docs/spec/deploy.md#compose-override`).

**Design.** One function of `jobs::io` checks the path of both commands before anything is read or written, only when the working folder is `/work`: links followed, the nearest folder of the path that exists; its device equal to that of `/`, `/tmp`, `/dev` or `/dev/shm` is exit 2 with the text of the spec. The text names the folder that holds the path as the volume, then `bigbrotr config env`, then the same command; for a path in `/tmp`, `/dev` or directly in `/` it names the install folder only. `export` takes `--month` beside `--since` and `--until` (`--month` with one of them is exit 2); its plan prints the first and the last day with `both days included`. Each plan prints its `stop` line, in the document as `stop`. Ordinary cases: `./exports/new/may` with neither folder there; a link inside the install folder to a folder inside it; February; the static binary, where `/tmp/may` is written. Out of scope: which form a path is (#2005, #2401).

**Acceptance**
- [ ] `io::path_that_ends_with_the_container` (the `cli` service of the release `compose.yaml`): `export --out /tmp/x`, `export --out /mnt/other/x`, `import /mnt/other/x` and a link of the install folder to `/mnt/other` exit 2 with the text of `cli.md#import`, and nothing is written; after the printed steps for `/mnt/other`, typed as printed, both commands run
- [ ] `export::month_is_both_ends`: `--month 2027-05` exports the events of May (UTC) and none of June; the plan prints `2027-05-01 → 2027-05-31 (UTC), both days included`
- [ ] `io::plans_say_stop`: the plans of `import` and `export` print the `stop` lines of the examples of `cli.md`, and `--json` holds them
