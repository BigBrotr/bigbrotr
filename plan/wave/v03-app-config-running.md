Title: Each role writes its config_run row at start; config check prints the hash of the file, the hash of each running role and the effect of each change; status says whether the file is applied
Type: Feature
Labels: critical
Milestone: v0.3
Lane: app, collect
Depends on: v03-schema-config-run

**Goal.** Before a restart the operator sees what the running roles use and what a change of the file will do.

**Context.** `crates/bigbrotr/src/doc.rs:86-118` and `crates/bigbrotr/src/render.rs` print no hash and no change; `status` gives `config_hash` and `config_applied` as `null` (`crates/bigbrotr/src/status/mod.rs:273-275`). Spec: `docs/spec/config.md#config-check` (the hash; the second example with the `apply` line), `#change-level`, `#reload` (the Restart column; the two `status` lines), `docs/spec/api.md#res-status`, `docs/spec/data.md#postgresql` (`config_run`). Before v0.5 there is no `refetch` line: a raise applies to new events and imports. collect writes its row beside its `config_log` row (`crates/bigbrotr/src/collect/`). The rows: #v03-schema-config-run. #1126 was closed as not planned.

**Design.** `config::normalized(&Config) -> serde_json::Value` (every table, each key at its value or default, sorted keys) and `config::hash`. Each role puts its row after the checks of its start: collect once it holds the collect lock, census and maintain at start, serve with its role (v0.6). `config check` reads the rows when PostgreSQL answers, prints `running: <role> <hash> (since …)` for each, and for each role whose hash differs, each changed key with its effect lines and one `apply` line from one table of keys and restarts. `status` sets `config_hash` (the file on disk) and `config_applied`. Hostile, race and restricted cases: a row whose `config` the build cannot read (from an older build: its hash only, "values not read"); a role that starts while `config check` reads (one read); PostgreSQL down (`running: not read`, exit 0).

**Acceptance**
- [ ] `config::hash_is_normalized`: two files that differ only in order, comments and keys at their default give one hash; a changed value gives another
- [ ] `config_check::running_line` (real engines): with rows of collect and maintain the first line names both hashes and starts; with PostgreSQL stopped it prints `running: not read` and exits 0
- [ ] `config_check::change_effects`: a level raise, a lowering and a kind set to `skip` against a running file print the lines of the second example of `docs/spec/config.md#config-check` (without the refetch lines), and the `apply` line names the roles of the Restart column of `#reload`
- [ ] `status::config_applied`: after a start of collect `config_applied` is true; after a changed value it is false and the text prints the two lines of `docs/spec/config.md#reload`; after a comment edit it stays true
- [ ] `collect::writes_config_run`: a start of collect writes its row with the hash of its file, by SQL; a start refused by its file writes none
