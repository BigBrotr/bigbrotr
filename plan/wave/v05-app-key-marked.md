Title: [collect] marked is a key of the configuration, and config check says what a change of it does
Type: Feature
Milestone: v0.5
Lane: app
Depends on: #726, #2001, v05-data-marked-step

**Goal.** An operator chooses with one line how much of a deleted, vanished or expired event is kept, and `config check` says before the restart what goes, from where and when.

**Context.** `docs/spec/config.md#marked`, `docs/spec/config.md#config-check` (the value line, the change of the key, the apply line, the line on `deletion`), `docs/spec/config.md#errors`, `docs/spec/config.md#reload` (restart maintain), `docs/spec/cli.md#init`. The keys of v0.5: #726. The structs: `crates/bigbrotr/src/config/`; the jobs: `crates/bigbrotr/src/maintain.rs` (#2001).

**Design.** `marked: Level` in the `[collect]` table, default `full`, without `skip`; `Derived` holds it, and maintain gives it to the day job and to the rebuilds. The change is found against the running configuration as the other keys are; it names `maintain` as the role to restart, and collect only when another key asks for it. `config_hash` of the `config_log` row does not hold it, as it does not hold `keep`. `init` writes the first line below, after `# default`, and `config check` prints the second, after `collect.default`. Both enter `docs/spec/config.md#example-default`, `docs/spec/cli.md#init` and `docs/spec/config.md#config-check` (with its line numbers) here, with `Spec change:`, because `check_origins` compares them with the binary:

```
# marked = "full"                    # highest level of a deleted, vanished or expired event: "full", "lean", "meta"; lowered for good
collect.marked                        full: a marked event keeps the level of its kind   default
```

Out of scope: the step (#v05-data-marked-step), the lines of `public` mode (#v06-app-check-public-marked).

**Acceptance**
- [ ] `config::marked_values`: absent gives `full` with origin `default`; `"lean"` and `"meta"` pass; `"skip"` exits 2 with the line and the text that names `prune --author` and `--id`; another word exits 2 with the three values
- [ ] `config::marked_change_lines`: `full` to `lean` prints the lines of the example of `docs/spec/config.md#config-check` with `docker compose restart maintain`; `lean` to `full` says that lowered events stay lowered; with `lean`, a raise of kind 5 from `meta` says that the rebuild of `deletion` lowers events
- [ ] `config::marked_needs_requests`: `marked = "lean"` with `"5" = "meta"` is the warning of `docs/spec/config.md#errors`, exit 0, and exit 3 with `--strict`
- [ ] `maintain::lowers_marked`: with `marked = "lean"` in the file, a stored event and its kind 5: after the day job of maintain, `bigbrotr event` prints it at `lean` with its mark; with the key absent, at `full`
- [ ] the golden files of `init` hold the line of the key, `config check --strict` passes on them, and `config::check_tests::check_origins` passes with the two lines in the specification
