Title: status, doctor and config check name the roles that do not run the file, from two hashes that each role writes at its start
Type: Feature
Labels: critical
Milestone: v0.3
Lane: app, core, collect, census, store, store-schema, store-ops
Depends on: v03-deploy-config-hash-per-role, v03-app-status-first-screen, #2242, #637

**Goal.** After any edit, restart or take-back, `status` says truly whether each running role runs the file, with the commands that mend it.

**Context.** `docs/spec/config.md#reload` (from "What `applied` means" on), `docs/spec/cli.md#status` (the row `config`), `#doctor`, `docs/spec/api.md#res-status`. Today the three configuration keys are `null` (`crates/bigbrotr/src/status/mod.rs`). #637 reads the rows of census and maintain; #2242 writes the census row. `deploy::env::stale()` is #559.

**Design.** At its start a role writes `config_loaded` and `config_started`, two new columns of `governor` and of `role_status` (the schema file; `Spec change: data.md#postgresql`): the hash of the values that it loaded (#v03-deploy-config-hash-per-role), and the `BIGBROTR_CONFIG_HASH` of its environment, NULL when unset. `status::build` computes the hash of each role from the file: a running role is applied when both equal it (NULL is not compared). One function gives the commands of "The fix": `config_fix` of the document, beside `config_applied` per role; `generated_current` is `deploy::env::stale()`, `null` with no install folder. `render::status` prints `applied` on the version line, else the `config` line. `config check` prints the same roles, and the commands on its `apply` line; `doctor` gives both in one warning. Out of scope: `/v1/status` (v0.6), the change block of `config check`.

**Acceptance**
- [ ] `status::applied_compares_role_hashes`: `[collect] since` changed with no restart: `not applied: collect` and the one way alone; `[census] canary` changed, both roles running: `not applied: census`; a key that no running role reads leaves `applied`; a stopped role is not compared
- [ ] `status::applied_needs_the_container_of_the_file`: collect restarted on the edited file with the old `BIGBROTR_CONFIG_HASH`, before and after `config env`: `not applied: collect` and the one way; `status::applied_is_what_the_role_loaded`: then the edit taken back: the fix is `docker compose up -d --force-recreate collect` alone
- [ ] `status::generated_files_stale`: a changed `BIGBROTR_BACKUP_URL` gives `applied` and `generated files stale` with the one way; after `config env`, neither
- [ ] `render::status_config_line`: the example of `config.md#reload` renders line by line, and no case of its table passes 80 columns
- [ ] `check::apply_line_is_the_fix`: `config check` on a file that collect does not run prints `not applied: collect`, `apply   bigbrotr config env && docker compose up -d` and `it restarts collect`; in the take-back state its `apply` line has that `--force-recreate` command alone
- [ ] `doctor::config_not_applied_is_a_warning`: in both states `doctor` exits 0 (3 with `--strict`); its `config` line starts with `!` and names collect; `findings` has one warning, key `config`, with the commands of `config_fix`; stale generated files alone give the same
