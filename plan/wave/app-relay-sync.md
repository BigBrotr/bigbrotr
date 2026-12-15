Title: bigbrotr relay sync prints the NIP-77 plan of one window with --dry-run, else queues a job that collect runs first
Type: Task
Labels: critical
Milestone: v0.2
Lane: app, collect
Depends on: net-fetch-end-pieces, store-sync-jobs, collect-scheduler-runs

**Goal.** `bigbrotr relay sync <url> --window W --dry-run` prints the plan of `docs/spec/collect.md#nip77` and writes nothing; without `--dry-run` it queues one `job` row that collect runs before its other history.

**Context.** The `relay sync` part of #584. Today `crates/bigbrotr/src/main.rs` sends `Command::Relay(RelayCmd::Sync { .. })` to `unbuilt("relay sync", out)` (line 89 on `dev` 94fac5a). Spec: `docs/spec/cli.md` (the `relay sync` row, v0.2; the `relay` commands dial through the budget of the roles), `docs/spec/collect.md#nip77` (the dry run example; "Without `--dry-run`"). Two lanes in one PR: a job that no collect takes is a command that does nothing. The CLI process has no governor, so it sets the history credit of its own pool once (`permit::Credit::set`).

**Design.** The dry run: `dedupe::Window::read` of the window gives the local set (`src = 0`) and the known ids; one NIP-77 session through `net::actor`; its `Piece` reports (#net-fetch-end-pieces) give the `count` and `window i/n` lines; the `Need` ids split into known bodies and wanted ones by the window's ids. It writes nothing to either engine. Without `--dry-run`: `queue_sync` (#store-sync-jobs), print the id, exit 0. collect's 30 s read takes a `sync:` job first (`take_sync`), runs its window as a history session of the relay's class, and ends the job with the session. Out of scope: the scheduler (#collect-scheduler-runs).

**Acceptance**
- [ ] `relay_sync::dry_run_writes_nothing`: against a replay NIP-77 relay whose set `COUNT` cuts into 3 pieces, the output has the local set, the `COUNT`, the 3 windows and their need and have counts, each equal to the test's own count of the replay set and the local rows; the row counts of both engines do not change
- [ ] `relay_sync::job_runs_window`: without `--dry-run` the command prints a job id and exits 0; with a collect running, the `neg` session of that window ends `ok` with `remote_ids` equal to the replay relay's set, and the job ends `done`
- [ ] `relay_sync::job_waits_without_collect`: with no collect the row stays `queued`; a collect started later runs it before any other history session of the relay, by the order of the `sessions` ids
