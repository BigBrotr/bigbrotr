Title: config env writes the backup target and the name of the installation for the services that read them, so an edit of .env reaches a role by the one way alone
Type: Feature
Labels: critical
Milestone: v0.3
Lane: deploy, app
Depends on: v03-deploy-role-files

**Goal.** A changed `BIGBROTR_BACKUP_URL` or `BIGBROTR_INSTANCE` reaches a role as a changed key does: by `bigbrotr config env && docker compose up -d`, and only the services that read the line are made again.

**Context.** `docs/spec/config.md#reload` ("The hash of a role"), `#errors` (the row of the backup target), `docs/spec/deploy.md#compose` (what `deploy/compose.yaml` holds), `#compose-yaml` (the generated file, the line `Built today:`). Today the release `compose.yaml` passes both lines to every service (`x-bigbrotr-env`). Measured on Docker 29.10.1 with Compose v5.8.1: after a changed line, `docker compose up -d` alone made every container again, collect too, with no `config env`; with the value written into the generated file for one service, the same edit and `up` made none, and the one way made that service alone.

**Design.** `deploy::env::plan` writes the value of `BIGBROTR_BACKUP_URL` into the `environment` of `migrate`, `maintain` and `cli` in `deploy/compose.yaml`, and that of `BIGBROTR_INSTANCE` into `maintain` and `cli`, each as a YAML string with every `$` doubled. `config env`, `config check`, `status` and `doctor` read the two lines from the file `.env`: the environment of the `cli` holds the values last applied. `x-bigbrotr-env` of the release `compose.yaml` loses both lines (`Spec change: deploy.md#compose-yaml`, with `tests/deploy/cli.rs`). A target that `Target` refuses is an error of `config check` and of `config env`, which then writes nothing; the message names the rule and never the value. Out of scope: the hash (#v03-app-role-keys), `status` (#v03-app-config-applied).

**Acceptance**
- [ ] `deploy::env_lines_through_config_env` (the release Compose): after an edit of `BIGBROTR_BACKUP_URL`, `docker compose up -d` alone makes no container again; the one way makes maintain again and not collect or census
- [ ] `deploy::env_value_as_written`: a `BIGBROTR_INSTANCE` that holds `$`, `"`, a space and `#` reaches maintain and the `cli` unchanged, and `docker compose config` reads the generated file
- [ ] `deploy::refused_target_writes_nothing`: with a password inside the endpoint of the target, or a query key other than `endpoint` and `region`, `config check` and `config env` exit 2 and print no part of the value; no file of `deploy/` and no line of `.env` changed
- [ ] `deploy::config_env_golden` holds with the two values; with an empty `BIGBROTR_BACKUP_URL` the generated file names no target, and the `setup` line of `status` says `backup none`
