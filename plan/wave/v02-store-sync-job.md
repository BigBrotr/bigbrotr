Title: Store queues a relay sync job, gives collect the oldest one, ends it, and queues it again after collect stops
Type: Feature
Labels: critical
Milestone: v0.2
Lane: store

**Goal.** A `relay sync` job is a `job` row that the CLI queues and that only collect takes, so the command and the role share one queue through PostgreSQL.

**Context.** `docs/spec/collect.md#nip77` ("Without `--dry-run`": the row `sync:<relay id>`; the collect lock is the job lock of every `sync:` row, so a `running` row at a start of collect belongs to a collect that ended). `docs/spec/data.md#postgresql` (the `job` table, "Job lock"). The collect lock: `Store::collect_lock`, `crates/store/src/pg/mod.rs`. No store code reads or writes a `sync:` row on `dev`; #1435 had such doors and was closed as not planned. The command and the role: #v02-app-relay-sync.

**Design.** In `Store`, with the SQL inline as `Store::write_probe` has it: `queue_sync(relay, window) -> i64` (the job id; `args` `{"from": <unix s>, "to": <unix s>}`, `to` exclusive); `take_sync() -> Option<SyncJob>`: in one statement, the oldest `queued` `sync:` row whose relay has no `running` row, under `FOR UPDATE SKIP LOCKED`, set `running` with `started`; `end_sync(id, ok)`: `done` or `failed`, with `ended`; `restart_sync()`: every `running` `sync:` row back to `queued`, which collect calls once it holds the collect lock. `SyncJob { id, relay, window }`. Hostile, race and restricted cases: an `args` that does not parse is ended `failed` and never given out; two takers are a case of the harden phase (one collect holds the lock); a user without `UPDATE` on `job` gets the error, never a silent `None`. Out of scope: the command and the role (#v02-app-relay-sync); other job names.

**Acceptance**
- [ ] `sync_job::queue_take_end` (real engines): `queue_sync` then `take_sync` gives the row `running` with its window and `started`; `end_sync` sets `done` or `failed` and `ended`; each read back by the test's own SQL on `job`
- [ ] `sync_job::order_and_prefix`: three queued rows of two relays come oldest first; a second row of a relay whose row is `running` is not given until the first ends; a `discover:`, `backup` or `migrate:` row is never given
- [ ] `sync_job::restart_queues_again`: a `running` row that a stopped collect left is `queued` after `restart_sync` and is the next row of `take_sync`; `done` and `failed` rows do not change
- [ ] `sync_job::empty_unknown_and_bad_args`: `take_sync` with no `sync:` row gives `None`; `end_sync` of an id that is no running `sync:` row changes no row and says so; a row whose `args` does not parse ends `failed` and the next row is given

Harden-phase boxes: on #2113 (build first, 2026-12-21).
