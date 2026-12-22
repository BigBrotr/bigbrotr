Title: A heavy migration waits in its job row: status shows it with its size, migrate --confirm consents, and maintain rewrites it one partition at a time under the governor
Type: Feature
Labels: critical
Milestone: v0.10
Lane: store-schema, store, app
Depends on: #625, #1005, #2166

**Goal.** A heavy migration that waits for consent shows in `status`; after `--confirm` maintain rewrites it partition by partition.

**Context.** `docs/spec/cli.md#migrate` and `#status` (the line `migration`), `docs/spec/data.md#migrations` ("Heavy migration"), `docs/spec/deploy.md#upgrade`, `docs/spec/flow.md#give-up-order`, `DECISIONS.md` ("A heavy migration waits in the `job` row"). On `dev` `migrate --confirm` inserts the row (`crates/store/src/migrations/cmd.rs`, `queue`), a rewrite with no row is `waiting` (`rewrites`), and no code takes the row. `migrate::heavy_waits_for_confirm` holds that rule: it becomes the test of box 1 and keeps its other cases. A `failed` row: #2166. No product file is heavy until the tag `0.10.0` (`docs/spec/data.md#fold`): each test adds a heavy test file, as that test does, and `migrations/` gains none.

**Design.** Doors and maintain take `Files`. After the files of both engines, also with nothing pending, `migrate` writes the missing row of each heavy file in the ClickHouse ledger (`args`: engine, version, name, `confirmed` false, partitions, bytes); `--confirm` sets `confirmed`. Store doors (`crates/store/src/migrations/`): the rewrite rows, the rewrite statements of one file on one partition, and the waiting and running rows in `Coordination::snapshot`. maintain takes a confirmed row as a heavy job of its table: one partition after each go-ahead, the last one done in the checkpoint, then `done`, or `failed` with the error. `status` prints the line `migration` from the snapshot. Hostile, race, restricted: `args` naming no file of this binary (`failed`); a `migrate` announcement mid-rewrite (maintain stops, #625); a refused statement (`failed` with the error).

**Acceptance**
- [ ] `migrate::heavy_waits_in_job_row` (a heavy test file; also from an empty database): after `migrate` the row is `queued` with `confirmed` false and the size that `--plan` prints, and `--plan --json` gives the rewrite `waiting`; after `--confirm=<name>` it is true and the rewrite `queued`; with the row deleted, a `migrate` with nothing pending writes it again; read back by SQL
- [ ] `maintain::runs_confirmed_rewrite`: with a confirmed row on a table of 3 partitions, `system.query_log` shows one rewrite statement from `admin` per partition, each after a fresh `may_start` row; the checkpoint names each partition and the row ends `done`; an unconfirmed row never runs
- [ ] `maintain::rewrite_waits_for_go_ahead`: with `bulk = pause` no rewrite statement runs, and the row stays `queued`
- [ ] `status::migration_line`: a waiting row prints the line with its `--confirm` command and size and `--json` names it in `warnings`; a running row prints the partitions done; with no row there is no line

Harden-phase boxes: on #2114 (build first, 2026-12-21).
