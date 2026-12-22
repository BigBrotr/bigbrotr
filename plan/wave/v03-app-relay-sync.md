Title: relay sync prints the NIP-77 plan of one window with --dry-run, else queues a sync job that collect runs before the other history of the relay
Type: Feature
Labels: critical
Milestone: v0.3
Lane: app, collect, store
Depends on: #2424

**Goal.** `bigbrotr relay sync <relay> --month M --dry-run` prints the plan of `docs/spec/collect.md#nip77` and writes nothing; else it queues one `job` row that collect runs.

**Context.** `docs/spec/collect.md#nip77` (the example; the name of the row, its turn, its end, a stop, the errors), `#limits`, `docs/spec/data.md#postgresql` ("Job lock", "One queued row per name"). Today it is `unbuilt`; its flags are #2424. On `dev`: `crates/store/src/pg/rows/job.rs` (`queue`, `end`), `dedupe::Window::read`, `actor::Report::Piece`, `probe::admitted`, `crates/bigbrotr/src/collect/history.rs`.

**Design.** Store: `queue_sync(relay, window)` gives the id of the new row or of the one that waits already; `sync_rows(first)` gives the waiting windows, oldest first: the `queued` rows, and at the first read of a collect also the `running` ones; `take` and `end` go by row id. collect reads them at each plan step, puts the window first for its relay, takes the row when the relay can be asked, and ends it with its last session. Dry run: the local set of the window, one NIP-77 session through its own actor, its `Piece` reports as the lines of the example, the need ids split into known bodies and wanted ones.

**Acceptance**
- [ ] `relay_sync::dry_run_writes_nothing`: a replay NIP-77 relay whose `COUNT` cuts the window into 3 pieces: text and `--json` give the local set, the count, and the need and have ids of each piece, equal to the test's own; no table gains a row
- [ ] `relay_sync::job_runs_window`: with collect running, the `neg` session of the window ends `ok` with `remote_ids` of the replay set and the row ends `done`; a relay that closes in that session gives `failed`; on a `paged` relay the window is a `req` walk
- [ ] `relay_sync::job_waits`: with no collect, or a paused host, the row stays `queued`; then it runs before any other history session of the relay
- [ ] `relay_sync::rows`: two windows of one relay are two rows, and both run; the same window twice is one; a row whose `args` do not parse, or of a relay now `blocked`, ends `failed`
- [ ] `relay_sync::errors`: an unknown URL exits 4; a future month, and a dry run on a `paged` relay, exit 2; a paused host exits 1 with the time; none writes a row
- [ ] `relay_sync::stop_runs_again`: a clean stop of collect during the session leaves the row `running`; the next start runs the window and ends it `done`

Harden-phase boxes: on #2116 and #2113 (build first, 2026-12-21).
