Title: config check prints the hash of the file, the hash of each running role, and for each running role each key that differs, with its effect and one apply line
Type: Feature
Milestone: v0.3
Lane: app
Depends on: v03-app-config-running

**Goal.** Before a restart the operator sees what each role runs, what a change of the file will do, and which roles to restart.

**Context.** `crates/bigbrotr/src/doc.rs:86-118` prints no hash and no change. Spec: `docs/spec/config.md#config-check` (the first line; the second example), `#change-level` (the effect of a level change), `#reload` (the Restart column; the steps after a change). No `refetch` line before v0.5. The hash, the rows of the roles and `config::differs`: #v03-app-config-running. The hint of `relay add` with a listed `[collect] relays` says "restart collect" (`crates/bigbrotr/src/relay/add.rs:509-519`), but census and maintain read the list too.

**Design.** `config check` reads the `config_run` rows once (`Coordination::config_runs`) and prints `running: <role> <hash> (since …)` per row on its first line. For each key that `config::differs` gives, one change line with the old and the new value and its origin, then the effect lines of `#change-level`. One `apply` line names the roles to restart, each once, with the `docker compose restart` command, and `config env` when the row of the key names it. `--json` holds each. The hint of `relay add` ends with that `apply` line. Hostile, race, restricted: a value of a row with control characters (printed inert); a role that starts while `config check` reads (one read); PostgreSQL down (`running: not read`, no change block, exit 0).

**Acceptance**
- [ ] `config_check::running_line` (real engines): with rows of collect and maintain the first line names both hashes and starts; with PostgreSQL stopped it prints `running: not read` and exits 0
- [ ] `config_check::change_effects`: a level raise, a lowering and a kind set to `skip` print the lines of the second example of `docs/spec/config.md#config-check` (without the refetch lines), and the `apply` line names collect
- [ ] `config_check::change_per_role` (real engines): with collect and census running, a changed `[census] canary` prints one change line and an `apply` line that names census only, and no change line after a restart of census; `new_connections_per_second` from 20 to 2 prints one change line for the key and an `apply` line that names collect and census
- [ ] `relay_add::listed_hint`: with a listed `[collect] relays`, `relay add` of a new URL prints the hint of the example of `docs/spec/cli.md#relay` (the line to add, then `bigbrotr config check` and its `apply` line)
