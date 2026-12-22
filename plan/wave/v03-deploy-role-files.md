Title: config env writes one file for each role, so a restart never loads an edit and docker compose up -d makes again exactly the roles whose keys changed
Type: Feature
Labels: critical
Milestone: v0.3
Lane: deploy, app
Depends on: v03-app-role-keys, #559, #564, #2217

**Goal.** One command sequence applies any change of `bigbrotr.toml`, `bigbrotr config env && docker compose up -d`, and a role runs only what was applied.

**Context.** `docs/spec/config.md#reload` ("One file for each role", "The files stay"), `docs/spec/deploy.md#compose-yaml` (the generated file, the line `Built today:`), `#upgrade` ("An installation with no `deploy/roles/`"). Today every role mounts the whole `bigbrotr.toml`: a restart loads an edit that nobody applied, and so does `migrate`, which Compose starts again at each `up` (measured). `config env` is #559, the release `compose.yaml` #564, the share of `migrate` #2217. The `relay add` text says `restart collect` (`crates/bigbrotr/src/relay/add.rs`); the `prune` texts are a box of #2167.

**Design.** After every check, `deploy::env::plan` adds `deploy/roles/<service>.<16 characters of role_hash>.toml` for `migrate`, `collect`, `census` and `maintain`, with the bytes of `config::role_file`, mode 0600. `apply` writes a file, new and renamed, when its name is missing or its bytes differ, and deletes none. `deploy/compose.yaml` mounts the file of each service at `/etc/bigbrotr/bigbrotr.toml`, read-only, long form, `create_host_path: false`. The release `compose.yaml` loses the `volumes` line of `x-bigbrotr` (`Spec change: deploy.md#compose-yaml`). `relay add` ends with the one way. Out of scope: the lines of `.env` (#v03-deploy-env-lines), the backup copy (#v03-store-ops-backup-install-files), `status` (#v03-app-config-applied), serve (v0.6).

**Acceptance**
- [ ] `deploy::up_recreates_only_changed_roles` (the release Compose): after a change of `[collect] since` and the one way, only the container of collect is new; after the change is taken back and the one way, collect mounts the first file again
- [ ] `deploy::restart_keeps_the_applied_file`: with a typing error in the file, and with a changed `memory`, a restart of each role before and after `config env` keeps the old values; `docker compose up -d` alone changes neither a role nor the reader limits
- [ ] `deploy::role_files_stay`: after three runs of `config env` with no `up`, then a restart, every role runs and no file of `deploy/roles/` changed; a file changed by hand is written again
- [ ] `deploy::missing_role_file`: with the file of collect deleted, `docker compose up -d` exits non-zero and makes no folder of that name; `./bigbrotr config env` writes it, and `up` then starts collect
- [ ] `deploy::config_env_golden` holds with the role files and the mounts; on a file that `config check` refuses, `config env` exits 2 and writes no file
- [ ] `relay::add_names_the_one_way`: the text of `relay add` and its example in `docs/spec/cli.md#relay` end with `bigbrotr config env && docker compose up -d`, not `restart collect`
