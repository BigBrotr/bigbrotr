Title: Each role takes the file through one view of its own keys, and two tests hold the Restart column of config.md to the views
Type: Feature
Labels: critical
Milestone: v0.3
Lane: app, collect

**Goal.** The Restart column of `docs/spec/config.md#reload` names every role that reads a key, and a test fails when the code makes a role read a key that its row leaves out.

**Context.** Spec: `docs/spec/config.md#reload` (a row for every key and reader, the mark "(from vX.Y)", serve from v0.6, the two tests). The roles take the file from `Config` and `Derived` at `crates/bigbrotr/src/collect/mod.rs:139-184`, `crates/bigbrotr/src/census.rs:57-104` and `crates/bigbrotr/src/maintain.rs:94-111`; maintain hands its whole `Derived` to `alerts::inputs` (`crates/bigbrotr/src/maintain/tick.rs:180`), which uses only the disk thresholds. Readers that later issues add: `keep` for collect (#2140), the Tor share (v0.5), the ranking bound (v0.10). `config_applied` and the `apply` line compare on `config::restarts`: #v03-app-config-running, #v03-app-config-check-running.

**Design.** `config::restarts`: for each key of `config::normalized`, the roles of its row whose release is at most the build's, and serve from v0.6. `config::view(role, &Config, &Seeds, today)` gives a typed value per role: its keys and what it computes from them at start (shares, gaps, thresholds, the window). The start of collect, census and maintain takes only its view, so no role reads the file beside it: maintain hands `alerts::inputs` the thresholds of its view, not `Derived`. `config::unnamed_readers(table)`: from a base file that sets every key, one other valid value per key; each pair (key, role) whose view differs between the two files and that the table does not name. Hostile, race, restricted: a key with no other value in the test (it fails, so a new key brings one); a value that changes a view only beside another key (the base file sets that key); a cell that names a role of a later release (counted from that release).

**Acceptance**
- [ ] `config::restarts_cover_every_key`: each key of `config::normalized` has an entry, equal to its row of the Restart column of `docs/spec/config.md#reload` (read at test time) at this release, serve added from v0.6; on that table with the cell of `memory` emptied, the check names `memory`, so a row that would leave a key to serve alone fails
- [ ] `config::restarts_name_every_reader`: `config::unnamed_readers` gives nothing on the table of `docs/spec/config.md#reload`; with maintain taken out of the `disk_free_min` row it gives (`disk_free_min`, maintain), and with census taken out of the `relays` row (`relays`, census)
- [ ] `config::views_at_v03`: `since` and `bandwidth` change the view of collect alone, `disk_free_min` those of collect and maintain, a listed `relays` those of collect, census and maintain; the start tests of the three roles pass unchanged
