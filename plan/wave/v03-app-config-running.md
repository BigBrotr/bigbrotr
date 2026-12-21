Title: Each role writes its config_run row at start; config check prints the hash of the file, the hash of each running role and the effect of each change; status says whether the file is applied
Type: Feature
Labels: critical
Milestone: v0.3
Lane: app, collect
Depends on: v03-schema-config-run

**Goal.** Before a restart the operator sees, per role, what runs and what a change of the file will do.

**Context.** `crates/bigbrotr/src/doc.rs:86-118` prints no hash and no change; `status` gives `config_hash` and `config_applied` as `null` (`crates/bigbrotr/src/status/mod.rs:273-275`). Spec: `docs/spec/config.md#config-check` (the hash; the second example), `#change-level`, `#reload` (the Restart column; when the file is applied; the two `status` lines), `docs/spec/api.md#res-status`, `docs/spec/data.md#postgresql` (`config_run`). No `refetch` line before v0.5. The rows: #v03-schema-config-run.

**Design.** `config::normalized(&Config) -> serde_json::Value` (each key at its value or default, sorted keys), `config::hash`, and one table `config::restarts` of keys and the roles of their Restart column. Each role puts its row after the checks of its start: collect once it holds the collect lock, census and maintain at start. Per running role, the keys whose roles name it are compared between the file and the row's `config` values: they give `config_applied` of `status` and the change lines of `config check` (effects, one `apply` line). `config check` prints `running: <role> <hash> (since …)` per row. Hostile, race, restricted: a row whose `config` the build cannot read (applied only at the file's hash); a role that starts while `config check` reads (one read); PostgreSQL down (`running: not read`, exit 0).

**Acceptance**
- [ ] `config::hash_is_normalized`: files that differ only in order, comments and keys at their default give one hash; a changed value another
- [ ] `config_check::running_line` (real engines): with rows of collect and maintain the first line names both hashes and starts; with PostgreSQL stopped it prints `running: not read` and exits 0
- [ ] `config_check::change_effects`: a level raise, a lowering and a kind set to `skip` print the lines of the second example of `docs/spec/config.md#config-check` (without the refetch lines), and the `apply` line names the roles of the Restart column of `#reload`
- [ ] `status::config_applied`: after a start of collect it is true; after a changed value it is false and the text prints the two lines of `docs/spec/config.md#reload`; after a comment edit it stays true
- [ ] `status::config_applied_per_role` (real engines): with collect and census running, a changed `[census]` key gives false and one change line, for census only; after a restart of census it is true and `config check` prints no change line, while collect's row keeps its older hash
- [ ] `collect::writes_config_run`: a start of collect writes its row with its file's hash (SQL); a start that its file refuses writes none
