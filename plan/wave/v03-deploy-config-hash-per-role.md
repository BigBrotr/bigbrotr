Title: config env writes the hash of the keys each role reads, so docker compose up -d restarts exactly the roles whose keys changed
Type: Feature
Labels: critical
Milestone: v0.3
Lane: deploy, app, collect, store-ops
Depends on: #559, #564

**Goal.** One command sequence applies any change of `bigbrotr.toml`: `bigbrotr config env && docker compose up -d`.

**Context.** `docs/spec/config.md#reload` ("One way to apply any change", the table, "A role reads only its rows"); `DECISIONS.md`, "One way to apply any change". Today the command depends on the key: two texts of `crates/store/src/ops/prune.rs`, and `crates/bigbrotr/src/relay/add.rs` with its example in `docs/spec/cli.md#relay`, say `docker compose restart collect`. Each role takes the whole parsed file (`crates/bigbrotr/src/config/mod.rs`, `Config`), so no code says which keys a role reads: collect and census both read `new_connections_per_second`, and maintain reads `relays` (`crates/bigbrotr/src/maintain.rs`). `config env` is #559.

**Design.** One table in the code, key to roles: the last column of the table of `config.md#reload`, for the release of the build. `config::for_role(&Config, role)` gives the file with every key that the table does not give the role at its default; `memory`, the one key with no default, is there `SMALLEST_MEMORY` (`6GB`). Collect, census and maintain start from it, after the check of the whole file. One function hashes that value: the hash of the role. `config env` writes it as `BIGBROTR_CONFIG_HASH` into the `environment` of that service in `deploy/compose.yaml`, so `docker compose up -d` recreates the roles whose keys changed and no other. The texts of `prune` and `relay add` name the one way. Out of scope: what `status` says of a role (#v03-app-config-applied); serve (v0.6: every key).

**Acceptance**
- [ ] `deploy::config_hash_per_role`: each key that the parser accepts has a row of the table of `config.md#reload`, and the table in the code equals it (a role marked "from vX.Y" from that release); a change of a key changes `BIGBROTR_CONFIG_HASH` of the roles of its row and of no other service
- [ ] `config::role_starts_from_its_keys`: with every key of a file at a value that is not its default, and `memory = "8GB"`, what each role starts from has the value of the file for each key of its rows and the default for every other one; for the census `memory` is `6GB`, and a change of `memory` leaves its hash
- [ ] `deploy::up_recreates_only_changed_roles` (the release Compose, real engines): after a change of `[collect] since`, `config env` and `docker compose up -d`, only the container of collect is new; `deploy::config_env_golden` holds with the hash lines
- [ ] `texts::no_compose_restart`: no text of `prune`, `relay add` and `docs/spec/cli.md#relay` holds `docker compose restart`; each prints `bigbrotr config env && docker compose up -d`
