Title: Each role writes its config_run row at start, and status says whether each running role runs the file, on the keys that the role reads
Type: Feature
Labels: critical
Milestone: v0.3
Lane: app, collect
Depends on: v03-schema-config-run, v03-app-config-readers, #2242

**Goal.** `status` says whether the running roles run the file on disk, per role and per key.

**Context.** `status` gives `config_hash` and `config_applied` as `null` (`crates/bigbrotr/src/status/mod.rs:273-275`). Spec: `docs/spec/config.md#config-check` (the hash), `#reload` (a row for every key; the Restart column names every role that reads the key; when the file is applied; the two `status` lines), `docs/spec/api.md#res-status`, `docs/spec/data.md#postgresql` (`config_run`). The rows: #v03-schema-config-run. `config::restarts` and the views of the roles: #v03-app-config-readers. The lines of `config check`: #v03-app-config-check-running. The `role_status` row of a running census, which box 4 needs: #2242.

**Design.** `config::normalized(&Config) -> serde_json::Value` (each key at its value or default, sorted keys) and `config::hash`. Each role puts its row after the checks of its start, with `at` the time it read the file: collect once it holds the collect lock, census and maintain at start. `config::differs(file, rows)` gives, per running role, the keys that `config::restarts` names for that role whose value in the row's `config` is not the file's: none for every role is `config_applied` true. Hostile, race, restricted: a row whose `config` the build cannot read (applied only at the file's hash); a role that starts while `status` reads (one read); a file that `status` cannot read (both keys `null`).

**Acceptance**
- [ ] `config::hash_is_normalized`: files that differ only in order, comments and keys at their default give one hash; a changed value another
- [ ] `config_run::each_role_writes` (real engines): a start of collect, of census and of maintain each writes its row with its file's hash and values (the test's own SQL); a start that its file refuses writes none
- [ ] `status::config_applied`: after a start of collect it is true; after a changed `[collect] since` it is false and the text prints the two lines of `docs/spec/config.md#reload`; after a comment edit it stays true
- [ ] `status::config_applied_per_role` (real engines): with collect and census running, a changed `[census] canary` gives false, and true after a restart of census alone, while collect's row keeps its older hash; `new_connections_per_second` from 20 to 2 gives false until collect and census have both restarted
