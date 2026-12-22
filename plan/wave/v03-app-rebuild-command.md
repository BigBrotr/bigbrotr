Title: rebuild <table> replaces maintain rebuild
Type: Task
Labels: critical
Milestone: v0.3
Lane: app, store-ops, measure

**Goal.** `bigbrotr rebuild <table>` is a command of its own, so a role is never a group of commands.

**Context.** `docs/spec/cli.md#command-tree`, `#rebuild`; `DECISIONS.md`, "One name for one thing on the command line". Today the command is `maintain rebuild` (`crates/bigbrotr/src/cli/args.rs`, `MaintainCmd`; `maintain::rebuild`), `bigbrotr maintain` with no further word starts the role, and the old form is in the texts of `prune` (`crates/store/src/ops/`), in the crash drill of `crates/replay/` (`docs/spec/code.md#crash-drill`) and in `docs/spec/data.md`, `statistics.md` and `config.md`, which the plan has renamed.

**Design.** `rebuild` moves to the top level with the same arguments and behaviour; `maintain` takes no subcommand. The document keeps its name, `bigbrotr.maintain.rebuild/1`, by the rule of `docs/spec/cli.md#status`, "The document": only a part of `status` takes a family name. No old name stays as a command or a hidden second name. The same pull request changes every consumer (the texts that name the command, the harness, the tests) and redraws the two examples of `cli.md#rebuild` in 80 columns. Out of scope: `tests/acceptance/` (the owner's: #v03-owner-acceptance-new-names), the question of `--drop-removed` (v0.4).

**Acceptance**
- [ ] `rebuild::command_at_the_top_level` (real engines): `rebuild id_index` rebuilds the locator as `maintain rebuild id_index` did, and `--json` prints `bigbrotr.maintain.rebuild/1`
- [ ] `cli::maintain_takes_no_subcommand`: `maintain rebuild id_index` exits 2 with the suggestion of the parser
- [ ] `prune::text_names_rebuild`: the plan of `prune --before` names `bigbrotr rebuild <table> --drop-removed`
- [ ] `texts::no_old_rebuild_name`: no string of `crates/*/src`, `docs/spec` and `deploy/` holds the command form `maintain rebuild ` with a table name or `<table>` after it, or `bigbrotr maintain rebuild`; the verb "maintain rebuilds" is not matched
- [ ] `render::rebuild_of_cli_md`: the documents of `cli.md#rebuild` render to its two examples, in at most 80 columns
