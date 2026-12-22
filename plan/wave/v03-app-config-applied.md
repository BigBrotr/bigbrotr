Title: status, doctor and config check name the roles that do not run the file, from the hash that each role writes at its start
Type: Feature
Labels: critical
Milestone: v0.3
Lane: app, core, collect, census, store, store-schema, store-ops
Depends on: v03-deploy-role-files, v03-app-status-first-screen, #2242, #637

**Goal.** After any edit of the file, `.env` or the secret files, `status` says truly whether each role runs it, and prints the one way.

**Context.** `docs/spec/config.md#reload` (from "What `applied` means" on), `docs/spec/cli.md#status` (the row `config`), `#doctor`, `docs/spec/api.md#res-status`. Today the configuration keys are `null` (`crates/bigbrotr/src/status/mod.rs`). #637 reads the rows of census and maintain; #2242 writes the census row. `deploy::env::stale()` is #559, `config::role_hash` #v03-app-role-keys.

**Design.** At its start a role computes `config::role_hash` from what it loaded (its file written again from its keys, its environment, its secret-file variables) and writes it as `config_loaded`, one new column of `governor` and of `role_status` (the schema file; `Spec change: data.md#postgresql`); each tick writes it again. The command gives `status::build` the hash of each role from the install folder. A `running`, `idle` or `paused` role is applied when the two are equal; a `stopped` or `stale` role is not compared (`null`). `config_fix` is the one way, or `[]`; `generated_current` is `deploy::env::stale()`. `render::status` prints `applied` on the version line, else the `config` lines. `config check` prints the same roles and its `apply` line; `doctor` gives both in one warning. Out of scope: `/v1/status` (v0.6), the change block of `config check`.

**Acceptance**
- [ ] `status::applied_compares_role_hashes`: `[collect] since` changed: `not applied: collect` and the one way; `[census] canary` changed: `not applied: census`; a key that no running role reads leaves `applied`; a `stopped` and a `stale` role are not compared, and with none to compare, or with no install folder, `config_applied` is `null`
- [ ] `status::applied_states`: each row of the case table of `config.md#reload`, set up as status rows and an install folder, gives its words and its fix
- [ ] `status::env_line_needs_both_commands` (the release Compose): after a changed `BIGBROTR_BACKUP_URL`, `not applied: maintain` and `generated files stale`; after `config env` alone, `not applied: maintain`; after `docker compose up -d`, `applied`
- [ ] `render::status_config_line`: the example of `config.md#reload` renders line by line; with four roles named and stale files no line passes 80 columns
- [ ] `check::apply_line_is_the_one_way`: on a file that collect does not run, `config check` prints `not applied: collect`, `apply   bigbrotr config env && docker compose up -d` and `it restarts collect`; with nothing to apply, no `apply` line
- [ ] `doctor::config_not_applied_is_a_warning`: `doctor` exits 0 (3 with `--strict`); its `config` line starts with `!` and names collect; `findings` has one warning, key `config`, with `config_fix`; stale generated files alone give the same
