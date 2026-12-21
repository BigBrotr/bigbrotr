Title: Each role writes its config_run row at start, and status says whether each running role runs the file, on the keys that the role reads
Type: Feature
Labels: critical
Milestone: v0.3
Lane: app, collect
Depends on: v03-schema-config-run

**Goal.** `status` says whether the running roles run the file on disk, per role and per key.

**Context.** `status` gives `config_hash` and `config_applied` as `null` (`crates/bigbrotr/src/status/mod.rs:273-275`). Spec: `docs/spec/config.md#config-check` (the hash), `#reload` (a row for every key; the Restart column names every role that reads the key; when the file is applied; the two `status` lines), `docs/spec/api.md#res-status`, `docs/spec/data.md#postgresql` (`config_run`). The roles read the file at `crates/bigbrotr/src/collect/mod.rs:137-182`, `crates/bigbrotr/src/census.rs:57-104` and `crates/bigbrotr/src/maintain.rs:94-111` (`relays` for `ListedRelayDown`, `disk_free_min`). The rows: #v03-schema-config-run. The lines of `config check`: #v03-app-config-check-running.

**Design.** `config::normalized(&Config) -> serde_json::Value` (each key at its value or default, sorted keys), `config::hash`, and one table `config::restarts`: for each key of the normalized form, the roles of its row in the Restart column, serve included. Each role puts its row after the checks of its start: collect once it holds the collect lock, census and maintain at start. `config::differs(file, rows)` gives, per running role, the keys of that role whose value in the row's `config` is not the file's: none for every role is `config_applied` true. A key with no entry would be compared for no role, so the cover test fails for it. Hostile, race, restricted: a row whose `config` the build cannot read (applied only at the file's hash); a role that starts while `status` reads (one read); a file that `status` cannot read (both keys `null`).

**Acceptance**
- [ ] `config::hash_is_normalized`: files that differ only in order, comments and keys at their default give one hash; a changed value another
- [ ] `config::restarts_cover_every_key`: each key of `config::normalized` has an entry in `config::restarts` with at least one role, and each entry equals the roles of its row in the Restart column of `docs/spec/config.md#reload` and serve (the test reads the table)
- [ ] `collect::writes_config_run`: a start of collect writes its row with its file's hash (SQL); a start that its file refuses writes none
- [ ] `status::config_applied`: after a start of collect it is true; after a changed `[collect] since` it is false and the text prints the two lines of `docs/spec/config.md#reload`; after a comment edit it stays true
- [ ] `status::config_applied_per_role` (real engines): with collect and census running, a changed `[census] canary` gives false, and true after a restart of census alone, while collect's row keeps its older hash; `new_connections_per_second` from 20 to 2 gives false until collect and census have both restarted
