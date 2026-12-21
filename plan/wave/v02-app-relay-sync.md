Title: relay sync prints the NIP-77 plan of one window with --dry-run, else queues a sync job that collect runs before the other history of the relay
Type: Feature
Labels: critical
Milestone: v0.2
Lane: app, collect
Depends on: v02-store-sync-job

**Goal.** `bigbrotr relay sync <url> --window W --dry-run` prints the plan of `docs/spec/collect.md#nip77` and writes nothing to the record; without `--dry-run` it queues one job that collect runs.

**Context.** `crates/bigbrotr/src/main.rs:122` sends `relay sync` to `unbuilt`; #1439 was closed as not planned. Spec: `docs/spec/collect.md#nip77` (the dry run example; "Without `--dry-run`": order, end of the row, errors), `docs/spec/collect.md#limits`. On `dev`: the local set (`dedupe::Window::read`), the piece reports of a NIP-77 session (`actor::Report::Piece`), one actor inside the shared budget (`probe::admitted`, `probe::count_more`), the history plan of collect. The queue: #v02-store-sync-job.

**Design.** Dry run: the local set and known ids of the window; one NIP-77 session through an actor of its own; the `Piece` reports give the `count` and `window i/n` lines; the need ids split into known bodies and wanted ones; each request counted. Without `--dry-run`: `queue_sync`, print the id, exit 0. collect: `restart_sync` after it takes the collect lock; at each plan step it takes a `sync:` row first, runs its window as a history session of the relay's class, and ends the row with the session. Hostile, race, restricted: a relay that closes mid dry run (exit 1, nothing written); a row of a relay now `blocked` (`failed`); a paused host (exit 1).

**Acceptance**
- [ ] `relay_sync::dry_run_writes_nothing`: against a replay NIP-77 relay whose `COUNT` cuts the window into 3 pieces, text and `--json` give the local set, the `COUNT`, the 3 windows and their need and have counts, each equal to the test's own count of the replay set and the local rows; `events`, `sightings`, `sessions` and `wanted` keep their counts, and `conns_hour` grew by its dials
- [ ] `relay_sync::job_runs_window`: without `--dry-run` it prints a job id and exits 0; with collect running, the `neg` session of the window ends `ok` with `remote_ids` equal to the replay set, and the row ends `done`
- [ ] `relay_sync::job_waits_without_collect`: with no collect the row stays `queued`; a collect started later runs it before any other history session of the relay (by `sessions`)
- [ ] `relay_sync::errors`: an unknown URL exits 4, `--window 2099-01` exits 2, a dry run on a `paged` replay relay exits 2 with `bigbrotr relay probe`, a paused host exits 1; none writes a row
- [ ] `relay_sync::restart_runs_again`: a clean stop of collect during the session leaves the row `running`; the next start runs the window and ends it `done`

Harden-phase boxes: on #2116 (build first, 2026-12-21).
