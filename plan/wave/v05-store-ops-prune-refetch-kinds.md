Title: prune and refetch take --kinds <list>, the one spelling of every command
Type: Task
Labels: critical
Milestone: v0.5
Lane: store-ops, app, data-io
Depends on: #764, #2179, #747

**Goal.** A person writes kinds the same way in `init`, `config check`, `export`, `stats`, `prune` and `refetch`: `--kinds 4,1059`.

**Context.** `docs/spec/cli.md#rules` (one spelling per flag), `#prune` (`prune --kinds <list> [--to lean|meta] [--before YYYY-MM]`; the confirmation is the kinds as typed; the examples of `--kinds` and `--import`, with lines of up to 141 columns), `#refetch`, `docs/spec/config.md#prune`. #764 and #2179 build `prune --kind N`, one number: the argument, the text `--kind {kind}` and the tests of `crates/store/src/ops/prune.rs`, `crates/store/tests/ops/prune.rs`, and from #2188 `crates/bigbrotr/src/prune.rs` and `tests/cli.rs`. #747 builds `refetch --kind N`.

**Design.** `prune --kinds` and `refetch --kinds` take a list of numbers and closed ranges by the parser of `init --kinds` and `export --kinds` (`0,3,10002`, `30000-30099`). `prune` runs one action per kind, in the order typed, under one confirmation: the plan prints one line per kind (rows, partitions, what goes) and one `check` line per kind, all before the one question; the person types the list as given, a script gives `--confirm=<the same list>`. When a rewrite has no room, the problem names the kinds done and the kinds left, and the same command goes on. The refusal while the file still stores a kind richer than the target names each such kind. `--kind` goes, with no second name, with its consumers: the arguments, the texts of `config check`, the tests, `docs/guide/`. The same pull request redraws the two examples of `cli.md#prune` in 80 columns.

**Acceptance**
- [ ] `prune::kinds_list` (real engines): `prune --kinds 4,1059 --to lean --confirm=4,1059` leaves both kinds at `lean` and every other kind as it was; `--confirm=4` and `--kind 4` exit 2 and change nothing
- [ ] `prune::kinds_plan_before_the_question`: the plan has one line and one `check` line per kind before the question, and `render::prune_of_cli_md` renders the examples of `--kinds` and `--import` in at most 80 columns
- [ ] `prune::kinds_stop_names_what_is_left`: with no room for the rewrite of kind 1059, the problem names 4 as done and 1059 as left, and the same command does the rest
- [ ] `refetch::kinds_list`: `refetch --kinds 30023,30078 --dry-run` prints one plan line per kind; `--kind 30023` exits 2
- [ ] `check::prune_hint_has_kinds`: `config check` on a file that lowers the encrypted group prints `bigbrotr prune --kinds 4,1059 --to lean`
- [ ] `texts::no_old_kind_flag`: no string of `crates/*/src`, `docs/spec` and `deploy/` holds the flag `--kind ` (the word with a space after it)
