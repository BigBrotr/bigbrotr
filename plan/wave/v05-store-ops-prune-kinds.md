Title: prune takes --kinds <list>, the one spelling of every command, under one plan and one question
Type: Task
Labels: critical
Milestone: v0.5
Lane: store-ops, app

**Goal.** A person writes kinds the same way in `init`, `config check`, `export`, `stats`, `refetch` and `prune`: `--kinds 4,1059`.

**Context.** `docs/spec/cli.md#rules` (one spelling per flag), `#prune` (`prune --kinds <list> [--to lean|meta] [--before YYYY-MM]`; the confirmation is the kinds as typed; the example of `--kinds`; the paragraph on a rewrite with no room), `docs/spec/config.md#prune`. `prune --kind N`, one number, is built: the argument, the text `--kind {kind}` and the tests of `crates/store/src/ops/prune.rs`, `crates/store/tests/ops/prune.rs`, `crates/bigbrotr/src/prune.rs` and `tests/cli.rs`.

**Design.** `prune --kinds` takes a list of numbers and closed ranges by the parser of `init --kinds` (`0,3,10002`, `30000-30099`). It runs one action per kind, in the order typed, under one confirmation: the plan prints one line per kind (rows, partitions, what goes) and one `check` line per kind, all before the one question; the person types the list as given, a script gives `--confirm=<the same list>`. When a rewrite has no room, the problem names the kinds done and the kinds left, and the same command goes on. The refusal while the file still stores a kind richer than the target names each such kind. `--kind` of `prune` goes, with no second name, with its consumers. The same pull request redraws the example of `--kinds` in 80 columns. Ordinary cases: a kind twice in the list (once in the plan); a kind with no row (its line says 0). Out of scope: `refetch` (#747 builds it with `--kinds`), `config check --kinds` (#2416).

**Acceptance**
- [ ] `prune::kinds_list` (real engines): `prune --kinds 4,1059 --to lean --confirm=4,1059` leaves both kinds at `lean` and every other kind as it was; `--confirm=4` and `--kind 4` exit 2 and change nothing
- [ ] `prune::kinds_plan_before_the_question`: the plan has one line and one `check` line per kind before the question, and `render::prune_kinds_of_cli_md` renders the example in at most 80 columns
- [ ] `prune::kinds_stop_names_what_is_left`: with no room for the rewrite of kind 1059, the problem names 4 as done and 1059 as left, and the same command does the rest
- [ ] `texts::no_old_kind_flag`: no string of `crates/*/src`, `docs/spec` and `deploy/` holds `prune --kind ` (with a space after it)
