Title: The help is grouped, lists the global options apart, gives examples that parse, and names no file of the repository
Type: Feature
Labels: critical
Milestone: v0.3
Lane: app, store, store-ops, store-schema, census

**Goal.** `bigbrotr --help` is the root help of `docs/spec/cli.md#command-tree`, and the help of each command shows its own options first and one to three examples.

**Context.** `docs/spec/cli.md#command-tree` (the help block; "The help of a command lists its own options first"), `#rules` (a text for people names a page of the documentation site, never a file of the repository), `#short-commands` (`completions`). The binary of today (`crates/bigbrotr/src/cli/`, the `StoreCmd` and `CensusCmd` of their crates): a flat list in the order of the code; 17 lines of help end with a path such as `(docs/spec/cli.md#migrate)`; the six global options stand among the options of every command; no help has an example; a usage error prints `Usage: bigbrotr relay block --config <CONFIG> <URL>`; `schema` says `json | metrics` and has `docs` too.

**Design.** A help template of clap gives the groups and the footer of the spec block (exit codes, the documentation URL of the version). The global options carry the heading `Global options` and come after the options of the command; `--config` has the value name `FILE` and stays out of the usage line. Each command has `after_help` with its examples, and the list line of a group names every subcommand. The help of `completions` gives the line that installs the script for each shell. The doc comments of `StoreCmd`, `BackupCmd`, `migrate` and `CensusCmd` in their crates lose their repository paths in the same pull request. Out of scope: the texts of errors (#v03-app-texts-name-the-site).

**Acceptance**
- [ ] `help::root_matches_spec`: `bigbrotr --help` equals the help block of `docs/spec/cli.md#command-tree` for the groups, the commands that this build has and the footer; no line is longer than 80 columns
- [ ] `help::examples_parse`: every command has one to three examples, and each example parses without an error
- [ ] `help::global_options_apart`: in the help of each command its own options come first and the global ones under `Global options`; a usage error of `relay block` prints `Usage: bigbrotr relay block [OPTIONS] <RELAY>`
- [ ] `texts::no_repository_path` (help part): no help text holds `docs/spec` or `.md#`
- [ ] `help::completions_install_lines`: `bigbrotr completions --help` holds the install line of `bash`, `zsh` and `fish`
