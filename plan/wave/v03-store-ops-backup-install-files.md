Title: Every backup holds bigbrotr.toml and your lines of .env as config env last read them, also the daily backup of maintain
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store-ops, deploy, app
Depends on: v03-deploy-role-files, #625

**Goal.** A restore finds the whole configuration in every backup, whoever made it.

**Context.** `docs/spec/deploy.md#compose` ("The copy for the backup"), `#backup` ("What a backup holds", the manifest). `backup run` copies the file of `-c` and the `.env` of its working folder (`crates/store/src/ops/backup/mod.rs`, `BackupCmd::run`). In maintain the file of `-c` becomes the file of the role, with its keys alone (#v03-deploy-role-files), and no `.env` is there, so its daily backup (#625) would hold neither. A mount of the two files does not help: a container keeps the old bytes of a file that an editor replaced by a rename. A folder mount shows the new file to the running container (measured on Docker 29.10.1: a file written new and renamed, a `sed -i` and an added file).

**Design.** `deploy::env::plan` adds `deploy/config/bigbrotr.toml`, the bytes of the checked file, and `deploy/config/env`, the lines of `env_lines`; each of mode 0600; `apply` writes each new and renames it, before `deploy/compose.yaml`. `deploy/compose.yaml` mounts the folder read-only into maintain at `/etc/bigbrotr/install`, long form with `create_host_path: false`. One function reads the two files of a folder for `Run.config`: it reads `/etc/bigbrotr/install` when that folder exists (the container of maintain: the daily backup, and `backup run` by `docker exec`), else `deploy/config` of the install folder. A missing file is a refusal with the fix `bigbrotr config env`; no manifest is written without both. A file there that is not a regular file is refused as today (`read_regular`), and `read_again` and `read_env` go. Out of scope: what a restore does with the files.

**Acceptance**
- [ ] `deploy::config_env_writes_the_copy`: `config env` writes `deploy/config/bigbrotr.toml` with the bytes of the file, comments too, and `deploy/config/env` with your lines and no line of the marked block; `deploy::config_env_golden` holds with both
- [ ] `backup::nightly_copies_the_install_files` (the release Compose): after a change of `[collect] since` and of `BIGBROTR_INSTANCE`, and `config env` alone, the running maintain reads the new bytes in its mount, and its next daily backup (injected clock) holds the new file and the new line
- [ ] `backup::run_copies_the_install_files`: `backup run` holds the two files of `deploy/config/`, also after an edit of `bigbrotr.toml` that `config env` has not read: `status` then says `generated files stale`; `backup run` by `docker exec` in the container of maintain holds the same two files
- [ ] `backup::missing_install_files`: with `deploy/config/env` deleted, `backup run` exits 2, names `bigbrotr config env` and writes no manifest
