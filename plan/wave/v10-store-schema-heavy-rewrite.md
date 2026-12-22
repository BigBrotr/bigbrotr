Title: A heavy migration waits in its job row: status shows it with its size, migrate --confirm consents, and maintain rewrites it one partition at a time under the governor
Type: Feature
Labels: critical
Milestone: v0.10
Lane: store-schema, store, app
Depends on: #625

**Goal.** A heavy migration that waits for consent shows in `status`; after `--confirm` maintain rewrites it partition by partition.

**Context.** `docs/spec/cli.md#migrate` ("The row of a heavy migration"), `#status` (the line `migration`), `docs/spec/api.md#res-status` (`maintain.migration`), `docs/spec/data.md#migrations` ("Heavy migration"), `docs/spec/deploy.md#upgrade`, `docs/spec/flow.md#give-up-order`; `DECISIONS.md`, "A heavy migration waits in the `job` row". On `dev` `migrate --confirm` writes the row (`crates/store/src/migrations/cmd.rs`, `queue`), a rewrite with no row reads `waiting` (`rewrites`), and no code takes the row. The test `migrate::heavy_waits_for_confirm` holds today's rule: it becomes the first box and keeps its other cases. No product file is heavy before the tag `0.10.0` (`docs/spec/data.md#fold`), so each test brings a heavy test file, as that test does, and `migrations/` gains none.

**Design.** After the files of both engines, also with nothing pending, `migrate` writes the missing row of each heavy file in the ClickHouse ledger; `--confirm` sets `confirmed`, and after a `failed` row it writes a new, confirmed one. Store: the rows with their state, and the rewrite statements of one file on one partition. maintain takes a confirmed row as a heavy job: one partition after each go-ahead, the last one done in the checkpoint, then `done`, or `failed` with the error; it copies the row into its status row. `args` that name no file of this binary end `failed`. A `migrate` that announces itself stops the rewrite between two partitions, as every heavy job (#625).

**Acceptance**
- [ ] `migrate::heavy_waits_in_job_row` (a heavy test file; also from an empty database): after `migrate` the row is `queued`, not confirmed, with the size that `--dry-run` prints, and `--dry-run --json` reads `waiting`; after `--confirm=<name>` it is confirmed and reads `queued`; with the row deleted, a `migrate` with nothing pending writes it again
- [ ] `maintain::runs_confirmed_rewrite`: on a table of 3 partitions, `system.query_log` shows one rewrite per partition, each after a fresh `may_start`; the checkpoint names each, and the row ends `done`; a row that is not confirmed never runs; a refused statement ends it `failed`
- [ ] `maintain::rewrite_waits_for_go_ahead`: with `bulk = pause` no rewrite runs and the row stays `queued`
- [ ] `status::migration_line`: a waiting row prints the line with its size and its `--confirm` command, a running one the partitions done; with ClickHouse down the line stays; with no row there is none

Harden-phase box: on #2114 (build first, 2026-12-21).
