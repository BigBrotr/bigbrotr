Title: A heavy migration waits in its job row: status shows it with its size, migrate --confirm consents, and maintain rewrites it one partition at a time under the governor
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store-schema, store, app
Depends on: #625

**Goal.** A heavy migration that waits for consent shows in `status`; after `--confirm` maintain rewrites it partition by partition under the go-ahead.

**Context.** `docs/spec/cli.md#migrate` (the job row of a heavy migration, `confirmed`, how maintain runs it; added by this plan), `docs/spec/cli.md#status` (the line `migration`, added by this plan), `docs/spec/deploy.md#upgrade`, `docs/spec/flow.md#give-up-order` (one heavy job at a time), `DECISIONS.md` ("A heavy migration waits in the `job` row"). On `dev` `migrate --confirm` inserts `migrate:clickhouse/<NNNN_name>` (`crates/store/src/migrations/cmd.rs`, `queue`), no code takes the row, and nothing in PostgreSQL says that a rewrite waits. The tick and the job table of maintain: #625 (no box of it takes this row). A `failed` row that `--confirm` cannot queue again: #2166.

**Design.** `migrate` writes the row when it applies the schema part of a heavy file (`args`: engine, version, name, `confirmed` false, partitions, bytes); `--confirm` sets `confirmed`. Store doors: the rows of the rewrites and the run of the rewrite statements of one file on one partition (`crates/store/src/migrations/`), and the waiting and running rows in the snapshot of `status` (`Coordination::snapshot`). maintain takes a confirmed row as a heavy job of its table: one partition after each go-ahead, the last partition done in the checkpoint, `done` at the end, `failed` with the error. `status` prints `migration  0014_tags_codec waits: bigbrotr migrate --confirm=0014_tags_codec · 88 partitions, 0.31 TB`, or the partitions done while it runs; `--json` names it in `warnings`. Hostile, race, restricted: `args` that name no file of this binary (`failed`, never run); a `migrate` announcement mid-rewrite (maintain stops, #625); a refused statement (`failed` with the error).

**Acceptance**
- [ ] `migrate::heavy_waits_in_job_row` (a heavy test file, real engines): after `migrate` the row is `queued` with `confirmed` false and the size that `--plan` prints; after `--confirm=<name>` it is true; read back by SQL
- [ ] `maintain::runs_confirmed_rewrite`: with a confirmed row on a table of 3 partitions, `system.query_log` shows one rewrite statement from `admin` per partition, each after a fresh `may_start` row; the checkpoint names each partition and the row ends `done`; an unconfirmed row never runs
- [ ] `maintain::rewrite_waits_for_go_ahead`: with `bulk = pause` no rewrite statement runs, and the row stays `queued`
- [ ] `status::migration_line`: a waiting row prints the line with its `--confirm` command and size and `--json` names it in `warnings`; a running row prints the partitions done; with no row there is no line

Harden-phase boxes: on #2114 (build first, 2026-12-21).
