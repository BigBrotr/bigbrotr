Title: relay sync prints the NIP-77 plan of one window with --dry-run, else queues a sync job that collect runs before the other history of the relay
Type: Feature
Labels: critical
Milestone: v0.3
Lane: app, collect, store
Depends on: #2331, #2507

**Goal.** `bigbrotr relay sync <relay> --month M --dry-run` prints the plan of `docs/spec/collect.md#nip77` and writes nothing; else it queues one `job` row for collect.

**Context.** `docs/spec/collect.md#nip77` (the example; the row, its turn, its end, a stop, the errors), `#limits`, `docs/spec/data.md#postgresql` ("Job lock", "One queued row per name"). On `dev`: `pg/rows/job.rs`, `dedupe::Window::read`, `actor::Report::Piece`, `probe::admitted`, `collect/history.rs` (its plan step runs only with a `since`). A large difference fills `wanted`: that path is #2507 and #2331; the one new queue is `job`.

**Design.** Store: `queue_sync(relay, window)` gives the id of the new or the waiting row; `sync_rows` gives the `queued` rows, oldest first, and at the first read after each new writer (a start, the end of a pause) also the `running` ones; `take` and `end` go by row id. collect reads them at each step, also with `since = "none"`. Dry run: the local set, one NIP-77 session through its own actor, the need ids split into known bodies and wanted ones. The comment of `job` in the schema file and `data.md` names `sync:<relay id>:<from>-<to>`.

**Acceptance**
- [ ] `relay_sync::dry_run_writes_nothing`: a replay relay whose `COUNT` cuts the window into 3 pieces: text and `--json` give the local set, the count, and the need and have ids of each piece, equal to the test's own; no table gains a row
- [ ] `relay_sync::job_runs_window`: the `neg` session of the window ends `ok` and the row `done`; a relay that closes in it, or of class `live` at its turn, gives `failed`; on a `paged` relay the window is a `req` walk
- [ ] `relay_sync::job_waits`: with no collect, or a paused host, the row stays `queued`; then it runs before other history of the relay, also with `since = "none"`
- [ ] `relay_sync::rows`: two windows of one relay are two rows; both run; the same window twice is one; a row of a relay now `blocked` ends `failed`
- [ ] `relay_sync::errors`: an unknown URL exits 4; a future month, a relay of class `live`, and a dry run on a `paged` relay exit 2; a dry run on a paused host exits 1 with the time; none writes a row
- [ ] `relay_sync::stop_runs_again`: a clean stop during the session leaves the row `running`; the next start ends it `done`; the same after the pause of a `prune --before`, with no restart

Harden-phase boxes: on #2116 and #2113 (build first, 2026-12-21).
