Title: Every list command takes --all: every row as text, one page document per line with --json
Type: Feature
Labels: critical
Milestone: v0.3
Lane: app, store-ops

**Goal.** A script gets every relay, session, check, absent relay or backup with one call, with no loop over `--cursor`.

**Context.** `docs/spec/cli.md#output` ("`--json` … a list is one page document (`--all`: one page per line)"), `#command-tree` ("Every command that prints a list takes `--limit`, `--cursor` and `--all`"). `--all` is in no flag list of the binary (`crates/bigbrotr/src/cli/args.rs`, `Page`): the page is 100 rows by default and 500 at most, and a caller follows `next` by hand. `backup verify --all` is another flag of another command (every partition) and stays.

**Design.** The shared page arguments gain `--all`, which conflicts with `--cursor`. With it the command reads page after page of the size `--limit` (default 100) until `next` is `null`, and prints as it reads: on a terminal the rows of one table with one header and the footer of the last page, in a pipe the rows, with `--json` one page document per line, each with its own `next`. Memory holds one page. The v0.3 lists: `relay list`, `relay show --sessions`, `relay show --checks`, `event <ref> --absence` (`bigbrotr.sightings/1`), `backup list`. The help of each names `--all` with an example (`bigbrotr relay list --json --all | jq -c '.items[]'`). Out of scope: the lists of v0.4 (`query`, `coverage`, `stats`: their issues use the same arguments).

**Acceptance**
- [ ] `relay::list_all_pages` (real engines, 250 relays): `relay list --all -q` prints 250 URLs; `--json --all --limit 100` prints 3 lines, each a `bigbrotr.relays/1` page, the last with `"next": null`
- [ ] `relay::sessions_and_checks_all`: `relay show <relay> --sessions --all` and `--checks --all` print every row once, in the order of the pages
- [ ] `event::absence_all`: `event <ref> --absence --all` on an event that 250 relays do not have prints 250 rows; with `--json`, 3 pages of `bigbrotr.sightings/1`
- [ ] `cli::all_conflicts_with_cursor`: `--all --cursor x` exits 2
- [ ] `backup::list_all_pages`: `backup list --all` prints every complete backup of a target with 120 backups
