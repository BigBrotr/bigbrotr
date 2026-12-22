Title: status, doctor and config check name the roles that do not run the file, from two hashes that each role writes at its start
Type: Feature
Labels: critical
Milestone: v0.3
Lane: app, core, collect, census, store, store-schema, store-ops
Depends on: v03-deploy-config-hash-per-role, v03-app-status-first-screen

**Goal.** After any edit, restart or take-back, `status` says truly whether each running role runs the file, and prints the command that mends it.

**Context.** `docs/spec/config.md#reload` ("What `applied` means", "The fix", the case table), `docs/spec/cli.md#status` (the row `config`), `#doctor`, `docs/spec/api.md#res-status`, `docs/spec/deploy.md#compose` (the stale rule). Today `config_hash`, `config_applied` and `generated_current` are `null` (`crates/bigbrotr/src/status/mod.rs`). `deploy::env::stale()` is #559.

**Design.** At its start a role writes two columns of its status row, `config_loaded` and `config_started` of `governor` and of `role_status` (the schema file and the DDL of `data.md#postgresql` gain them, `Spec change: data.md#postgresql`): the hash of the values that it loaded (#v03-deploy-config-hash-per-role), and the `BIGBROTR_CONFIG_HASH` of its environment, NULL when unset. `status::build` computes the hash of each role from the file: a running role is applied when both equal it (NULL is not compared). The document gains `config_applied` per role and `config_fix`, the commands of the rule "The fix"; `generated_current` is `deploy::env::stale()`, `null` with no install folder. `render::status` prints `applied` on the version line, else the `config` line. `doctor` and the first line of `config check` name the same roles. Tests set `BIGBROTR_CONFIG_HASH` as Compose does. Out of scope: `/v1/status` (v0.6), the change block of `config check`.

**Acceptance**
- [ ] `status::applied_compares_role_hashes` (real engines): `[collect] since` changed with no restart: `not applied: collect`, the one way, no `--force-recreate` line; a key that no running role reads leaves `applied`; a stopped role is not compared
- [ ] `status::applied_needs_the_container_of_the_file`: collect restarted on the edited file with the old `BIGBROTR_CONFIG_HASH`, before and after `config env`: `not applied: collect` and the one way
- [ ] `status::applied_is_what_the_role_loaded`: that restart, then the edit taken back: `not applied: collect`, and the fix is `docker compose up -d --force-recreate collect` alone
- [ ] `status::generated_files_stale`: a changed `BIGBROTR_BACKUP_URL` gives `applied` and `generated files stale` with the one way; after `config env`, neither
- [ ] `render::status_config_line`: the example of `config.md#reload` renders line by line, and no line of a case of its table is longer than 80 columns
- [ ] `check::apply_line_is_the_one_way`: `config check` on a file that collect does not run prints `not applied: collect`, `apply   bigbrotr config env && docker compose up -d` and `it restarts collect`; `doctor` names the same role
