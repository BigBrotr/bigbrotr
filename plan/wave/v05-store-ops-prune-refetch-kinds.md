Title: prune and refetch take --kinds <list>, the one spelling of every command
Type: Task
Labels: critical
Milestone: v0.5
Lane: store-ops, app, data-io
Depends on: #764, #2179, #747

**Goal.** A person writes kinds the same way in `init`, `config check`, `export`, `stats`, `prune` and `refetch`: `--kinds 4,1059`.

**Context.** `docs/spec/cli.md#rules` (one spelling per flag), `#prune` (`prune --kinds <list> [--to lean|meta] [--before YYYY-MM]`, the confirmation is the kinds as typed), `#refetch`, `docs/spec/config.md#prune`; `DECISIONS.md`, "One name for one thing on the command line". #764 and #2179 build `prune --kind N` (one kind, repeatable), #747 builds `refetch --kind N`.

**Design.** `prune --kinds` and `refetch --kinds` take a list of numbers and closed ranges by the parser that `init --kinds` and `export --kinds` use (`0,3,10002`, `30000-30099`). `prune` runs one action per kind of the list, in the order typed, under one confirmation: on a terminal the person types the list as given, in a script `--confirm=<the same list>`. The refusal while the file still stores a kind richer than the target names each such kind. `--kind` goes, with no second name, in the same pull request as its consumers: the arguments, the texts that `config check` prints (`bigbrotr prune --kinds 4,1059 --to lean`), the tests, `docs/guide/`. Out of scope: what a prune does to the tables.

**Acceptance**
- [ ] `prune::kinds_list` (real engines): `prune --kinds 4,1059 --to lean --confirm=4,1059` leaves both kinds at `lean` and every other kind as it was; `--kind 4` exits 2
- [ ] `prune::kinds_confirmation_is_the_list`: `--confirm=4` for `--kinds 4,1059` exits 2 and changes nothing
- [ ] `refetch::kinds_list`: `refetch --kinds 30023,30078 --dry-run` prints one plan line per kind; `--kind 30023` exits 2
- [ ] `check::prune_hint_has_kinds`: `config check` on a file that lowers the encrypted group prints `bigbrotr prune --kinds 4,1059 --to lean`
- [ ] `texts::no_old_kind_flag`: no string of `crates/*/src`, `docs/spec` and `deploy/` holds `prune --kind ` or `refetch --kind `
