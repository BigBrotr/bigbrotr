Title: A long command says in its plan whether a person may stop it
Type: Feature
Labels: critical
Milestone: v0.3
Lane: app, store-ops
Depends on: v03-app-ops-texts, v03-store-ops-operator-flags, v03-app-rebuild-command

**Goal.** Before a command runs for minutes or hours, its plan says what a lost SSH session or Ctrl-C does.

**Context.** `docs/spec/cli.md#output` ("A command that runs for minutes or hours in the foreground … says in its plan whether a person may stop it, on a line `stop`"), `#exit-codes` (130: the command says what it already wrote), `#backup` (a restore does not continue), `docs/spec/deploy.md#backup-verify` (the proofs of a cycle stay), `docs/spec/statistics.md#rebuild` (a rebuild fills `<table>_next`). The v0.3 commands of that kind: `restore`, `backup verify --all`, `scrub`, `rebuild`, `doctor --full`. None says it today; the operator learns it by trying.

**Design.** Each of the five documents gains `stop`: `safe` or `not_safe`, and one sentence. The facts: `restore` is `not_safe` (`a restore starts again at zero: run it in tmux`); `backup verify --all` is `safe` (`the proofs of the partitions done stay; the same command goes on with the next one`); `scrub` and `doctor --full` are `safe` (`it writes nothing`); `rebuild` is `safe` (`the old table answers until the last step; the same command starts the table again`). The text prints the `stop` line last in the plan, before the first progress line. On SIGINT each command prints what it wrote and exits 130. Out of scope: `import` and `export` (v0.4, their issue), a restore that continues (v1.0).

**Acceptance**
- [ ] `render::stop_line_of_each_long_command`: the plan of `restore --dry-run`, `backup verify --all`, `scrub`, `rebuild id_index` and `doctor --full` holds its `stop` line with the sentence of the design, and `--json` the field `stop`
- [ ] `rebuild::interrupted_then_again` (real engines): a `rebuild id_index` stopped by SIGINT after its first month exits 130 and says what it wrote; reads of the table answer meanwhile; the same command then ends with the whole table
- [ ] `backup::verify_all_goes_on`: `backup verify <id> --all` stopped after 2 of 5 partitions and run again proves the 3 others and no partition twice
