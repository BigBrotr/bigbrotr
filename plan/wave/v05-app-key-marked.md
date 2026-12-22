Title: [collect] marked is a key of the configuration, and config check says what a change of it does
Type: Feature
Milestone: v0.5
Lane: app
Depends on: #726

**Goal.** An operator chooses with one line how much of a deleted, vanished or expired event is kept, and `config check` says before the restart that the loss is for good.

**Context.** `docs/spec/config.md#marked` (values, rules), `docs/spec/config.md#config-check` (the value line, the change of the key, the apply line), `docs/spec/config.md#errors`, `docs/spec/config.md#reload` (restart maintain), the line of `docs/spec/config.md#example-default` and `docs/spec/cli.md#init`. The keys of v0.5: #726. The structs: `crates/bigbrotr/src/config/`.

**Design.** `marked: Level` in the `[collect]` table, default `full`, without `skip`; `Derived` gives it to maintain. `init` writes its commented line. The change is found against the running configuration as the other keys are; it names `maintain` as the role to restart, and collect only when another key asks for it. `config_hash` of the `config_log` row does not hold it, as it does not hold `keep`. Out of scope: the step that applies it (#v05-data-marked-step), the lines of `public` mode (#v06-app-check-public-marked).

**Acceptance**
- [ ] `config::marked_values`: absent gives `full` with origin `default`; `"lean"` and `"meta"` pass; `"skip"` exits 2 with the line and the text that names `prune --author` and `--id`; another word exits 2 with the three values
- [ ] `config::marked_change_lines`: `full` to `lean` prints the lines of the example of `docs/spec/config.md#config-check` with `docker compose restart maintain`; `lean` to `full` says that lowered events stay lowered
- [ ] `config::marked_needs_requests`: `marked = "lean"` with `"5" = "meta"` is the warning of `docs/spec/config.md#errors`, exit 0, and exit 3 with `--strict`
- [ ] the golden files of `init` hold the line of the key, and `config check --strict` passes on them
