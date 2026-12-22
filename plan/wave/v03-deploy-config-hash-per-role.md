Title: config env writes the hash of the keys each role reads, so docker compose up -d restarts exactly the roles whose keys changed
Type: Feature
Labels: critical
Milestone: v0.3
Lane: deploy, app, collect, census, store-schema
Depends on: #559

**Goal.** One command sequence applies any change of `bigbrotr.toml`: `bigbrotr config env && docker compose up -d`.

**Context.** `docs/spec/config.md#reload` ("One way to apply any change", the table with the column "Roles that restart"), `docs/spec/deploy.md#compose` (what `deploy/compose.yaml` holds), `docs/spec/cli.md#short-commands` (`config env`); `DECISIONS.md`, "One way to apply any change of the configuration". Before this issue the command to run depends on the key. `config env` and its plan are #559 (`crates/bigbrotr/src/deploy/`).

**Design.** `deploy::env::plan` computes, for each role, a hash over the values of the keys that the role reads: one table in the code, key to roles, which is the last column of the table of `config.md#reload`. It writes the hash as `BIGBROTR_CONFIG_HASH` into the `environment` of that service in `deploy/compose.yaml`. So `docker compose up -d` recreates those roles and no other. `config check` prints the one `apply` line with the roles that it restarts. Each role writes its hash into its status row (a column of the `governor` row and of `role_status`: the schema file and the DDL of `data.md#postgresql` gain it, `Spec change: data.md#postgresql`), and `status`, `doctor` and `config check` say `applied` when every running role has the hash that `config env` would write now, else `not applied: <roles>`: the hash of the whole file is never what is compared. No text of the binary names `docker compose restart <role>` for a change of the file. Out of scope: a hot reload.

**Acceptance**
- [ ] `deploy::config_hash_per_role`: for each row of the table of `docs/spec/config.md#reload`, a change of the key changes `BIGBROTR_CONFIG_HASH` of the roles of its last column and of no other service; the table of the code and the table of the spec name the same roles per key
- [ ] `deploy::up_recreates_only_changed_roles` (the release Compose, real engines): after a change of `[collect] since`, `config env` and `docker compose up -d`, the container of collect is new and those of census and maintain are the same
- [ ] `deploy::config_env_golden` holds with the hash lines in the golden `deploy/compose.yaml`
- [ ] `check::apply_line_is_the_one_way`: `config check` on a changed file prints `apply   bigbrotr config env && docker compose up -d` and the roles that restart, and no `docker compose restart` line
- [ ] `status::applied_compares_role_hashes` (real engines): after a change of `[collect] since` with no restart, `status` prints `not applied: collect` and `config_applied` is false; a change of a key that no running role reads leaves `applied`
