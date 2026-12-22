Title: config env writes one file for each role, so a restart never loads an edit and docker compose up -d makes again exactly the roles whose keys changed
Type: Feature
Labels: critical
Milestone: v0.3
Lane: deploy, app, store-ops
Depends on: v03-app-role-keys, #559, #564, #2217

**Goal.** One command sequence applies any change of `bigbrotr.toml`, `bigbrotr config env && docker compose up -d`, and a role runs only what was applied.

**Context.** `docs/spec/config.md#reload` ("One file for each role", "The files stay"), `docs/spec/deploy.md#one-run`, `#compose-yaml` (`Built today:`), `#upgrade` ("An installation with no `deploy/roles/`"). Today every role mounts the whole `bigbrotr.toml`: a restart loads an edit that nobody applied, and so does `migrate`, which Compose starts again at each `up` (measured). `config env` is #559, the share of `migrate` #2217. `relay add` and a refused `prune` say `restart collect` (`crates/bigbrotr/src/relay/add.rs`, `crates/store/src/ops/prune.rs`).

**Design.** After every check, `deploy::env::plan` adds `deploy/roles/<service>.<16 characters of role_hash>.toml` for `migrate`, `collect`, `census` and `maintain`: the bytes of `config::role_file`, mode 0600. `config env` holds `File::lock` on `deploy/` while it reads and writes. It writes a file, new, synced and renamed, when its name is missing or its bytes differ, and deletes none; then `deploy/compose.yaml`, then the marked block. `deploy/compose.yaml` mounts the file of each service at `/etc/bigbrotr/bigbrotr.toml`, read-only, long form, `create_host_path: false`. The release `compose.yaml` loses the `volumes` line of `x-bigbrotr` (`Spec change: deploy.md#compose-yaml`). Out of scope: `.env` (#v03-deploy-env-lines), the backup copy (#v03-store-ops-backup-install-files), `status` (#v03-app-config-applied), serve (v0.6).

**Acceptance**
- [ ] `deploy::up_recreates_only_changed_roles` (the release Compose): after a change of `[collect] since` and the one way, only the container of collect is new; after the take-back and the one way, it mounts the first file again
- [ ] `deploy::restart_keeps_the_applied_file`: with a typing error in the file, and with a changed `memory`, a restart of each role before and after `config env` keeps the old values; `docker compose up -d` alone changes neither a role nor the reader limits
- [ ] `deploy::role_files_stay`: after three runs of `config env` with no `up`, then a restart, every role runs and no role file changed; one changed by hand is written again
- [ ] `deploy::missing_role_file`: with the file of collect deleted, `docker compose up -d` exits non-zero and makes no folder of that name; `./bigbrotr config env` writes it, and `up` then starts collect
- [ ] `deploy::config_env_golden` holds with the role files and the mounts; on a refused file `config env` exits 2 and writes nothing; with `deploy/roles/` read-only it exits 1, `deploy/compose.yaml` and the block unchanged
- [ ] `relay::add_names_the_one_way`, `prune::fix_names_the_one_way`: `relay add`, a refused `prune` (`--before`, `--kind`) and their examples in `docs/spec/cli.md` end with `bigbrotr config env && docker compose up -d`, not `restart collect`
