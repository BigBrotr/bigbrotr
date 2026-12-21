Title: A heavy migration waits in its job row: status shows it with its size, migrate --confirm consents, and maintain rewrites it one partition at a time under the governor
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store-schema, store, app
Depends on: #625

**Goal.** A heavy migration that waits for consent shows in `status`; after `--confirm` maintain rewrites it partition by partition.

**Context.** `docs/spec/cli.md#migrate` (the job row of a heavy migration, `confirmed`, the state, how maintain runs it) and `#status` (the line `migration`), added by this plan; `docs/spec/deploy.md#upgrade`, `docs/spec/flow.md#give-up-order`, `DECISIONS.md` ("A heavy migration waits in the `job` row"). On `dev` `migrate --confirm` inserts `migrate:clickhouse/<NNNN_name>` (`crates/store/src/migrations/cmd.rs`, `queue`), a rewrite with no row is `waiting` (`rewrites`), and no code takes the row. #2193 prints the state of each rewrite in the text of `migrate`. The tick and the job table of maintain: #625. A `failed` row that `--confirm` cannot queue again: #2166.

**Design.** `migrate` writes the row when it applies the schema part of a heavy file (`args`: engine, version, name, `confirmed` false, partitions, bytes); `--confirm` sets `confirmed`; `bigbrotr.migrate/1` gives a row with `confirmed` false the state `waiting`, never `queued`. Store doors: the rewrite rows, the rewrite statements of one file on one partition (`crates/store/src/migrations/`), and the waiting and running rows in the `status` snapshot (`Coordination::snapshot`). maintain takes a confirmed row as a heavy job of its table: one partition after each go-ahead, the last partition done in the checkpoint, `done` at the end, `failed` with the error. `status` prints the line `migration` (its `--confirm` command, partitions, bytes), or the partitions done while running; `--json` names it in `warnings`. Hostile, race, restricted: `args` naming no file of this binary (`failed`); a `migrate` announcement mid-rewrite (maintain stops, #625); a refused statement (`failed` with the error).

**Acceptance**
- [ ] `migrate::heavy_waits_in_job_row` (a heavy test file, real engines): after `migrate` the row is `queued` with `confirmed` false and the size that `--plan` prints, and `--plan --json` gives the rewrite `waiting`; after `--confirm=<name>` it is true and the rewrite `queued`; read back by SQL
- [ ] `maintain::runs_confirmed_rewrite`: with a confirmed row on a table of 3 partitions, `system.query_log` shows one rewrite statement from `admin` per partition, each after a fresh `may_start` row; the checkpoint names each partition and the row ends `done`; an unconfirmed row never runs
- [ ] `maintain::rewrite_waits_for_go_ahead`: with `bulk = pause` no rewrite statement runs, and the row stays `queued`
- [ ] `status::migration_line`: a waiting row prints the line with its `--confirm` command and size and `--json` names it in `warnings`; a running row prints the partitions done; with no row there is no line

Harden-phase boxes: on #2114 (build first, 2026-12-21).
