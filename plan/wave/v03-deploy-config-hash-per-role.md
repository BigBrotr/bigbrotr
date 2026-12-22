Title: config env writes the hash of the keys each role reads, so docker compose up -d restarts exactly the roles whose keys changed
Type: Feature
Labels: critical
Milestone: v0.3
Lane: deploy, app, collect, census, store, store-ops, store-schema
Depends on: #559, #564

**Goal.** One command sequence applies any change of `bigbrotr.toml`: `bigbrotr config env && docker compose up -d`.

**Context.** `docs/spec/config.md#reload` ("One way to apply any change", "What `applied` compares"), `docs/spec/api.md#res-status` (`config_hash`, `config_applied`); `DECISIONS.md`, "One way to apply any change". Today the command depends on the key: two texts of `crates/store/src/ops/prune.rs`, and `crates/bigbrotr/src/relay/add.rs` with its example in `docs/spec/cli.md#relay`, say `docker compose restart collect`. `config env` is #559.

**Design.** One function gives, for a role, a hash over the values of the keys that it reads: one table in the code, key to roles, the last column of the table of `config.md#reload`. `config env` writes it as `BIGBROTR_CONFIG_HASH` into the `environment` of that service in `deploy/compose.yaml`: it only makes `docker compose up -d` recreate those roles and no other. At its start a role computes the hash from the values that it loaded and writes it into its status row (a column of the `governor` row and of `role_status`: the schema file and the DDL of `data.md#postgresql` gain it, `Spec change: data.md#postgresql`). `status`, `doctor` and `config check` compare it with the hash of the file for that role: `applied`, else `not applied: <roles>`; `config_hash` is the hash of the file that `status` reads. A role that both commands leave `not applied` started by itself on an edit that was taken back: the text names `docker compose up -d --force-recreate <role>`. No text names `docker compose restart <role>`.

**Acceptance**
- [ ] `deploy::config_hash_per_role`: for each row of the table of `config.md#reload`, a change of the key changes `BIGBROTR_CONFIG_HASH` of the roles of its last column and of no other service
- [ ] `deploy::up_recreates_only_changed_roles` (the release Compose, real engines): after a change of `[collect] since`, `config env` and `docker compose up -d`, only the container of collect is new; `deploy::config_env_golden` holds with the hash lines
- [ ] `check::apply_line_is_the_one_way`: `config check` on a changed file prints `apply   bigbrotr config env && docker compose up -d` and the roles that restart; no text of `prune` and `relay add` holds `docker compose restart`
- [ ] `status::applied_compares_role_hashes` (real engines): after a change of `[collect] since` with no restart, `status` prints `not applied: collect`; a change of a key that no running role reads leaves `applied`
- [ ] `status::applied_is_what_the_role_loaded` (real engines): an edit, a restart of the same container, the edit taken back: `status` prints `not applied: collect` with the `--force-recreate` line
