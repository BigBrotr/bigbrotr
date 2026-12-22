Title: maintain rewrites a confirmed heavy migration one partition at a time under the governor, ends it with KILL MUTATION, and status shows what waits
Type: Feature
Labels: critical
Milestone: v0.10
Lane: store-schema, store, app
Depends on: #625

**Goal.** A heavy migration that waits for consent shows in `status`; after `--confirm` maintain rewrites it partition by partition, and no stop or failure leaves a mutation behind.

**Context.** `docs/spec/cli.md#migrate` ("The rewrite of a heavy migration": the wait, the new installation, the room, the mutation), `#status` (the line `migration`), `docs/spec/api.md#res-status` (`maintain.migration`), `docs/spec/data.md#migrations`, `#compaction` (its room and its wait for replaced parts), `docs/spec/deploy.md#upgrade` step 2; `DECISIONS.md`, "A heavy migration with no `job` row". On `dev` `migrate --confirm` queues the row and a rewrite with no row reads `waiting` (`crates/store/src/migrations/cmd.rs`); no code takes the row. No product file is heavy before the tag `0.10.0`, so each test brings a heavy test file, as `heavy_waits_for_confirm` does.

**Design.** Store: the heavy files of the ledger with their state and size; the rewrite of one file on one partition; its end, by the table and the command in `system.mutations`. `migrate` writes the `done` row as a step beside its user step, which `restore` does not run and whose rows its empty check (`ops/restore.rs`) leaves out. `needs_free_bytes` becomes the history guard plus 1.4 × the largest partition. maintain runs a `queued` row as a heavy job of #625 and fills `maintain.migration`; its cancel of an announcement calls the same end.

**Acceptance**
- [ ] `migrate::heavy_on_new_installation`: from an empty database the row is `done` and `status` has no line; a filled table with no row reads `waiting`, also after a `backup run` and a `restore` into engines that `migrate` filled
- [ ] `maintain::runs_confirmed_rewrite`: on a table of 3 partitions `system.query_log` shows one rewrite per partition, each after a fresh `may_start`, and the row ends `done`; of two confirmed files the lower number runs first
- [ ] `maintain::failed_rewrite_leaves_no_mutation`: a refused statement ends the row `failed`, `system.mutations` has no row with `is_done = 0`, and a `DELETE` on the table works; with the cause gone `--confirm` ends `done`
- [ ] `maintain::rewrite_waits`: with `bulk = pause`, or with no room (`missing_free_bytes` in the document and the line), no rewrite runs and the row stays `queued`
- [ ] `maintain::announce_ends_rewrite`: a `migration_announce` row during a slowed rewrite leaves no mutation and frees the schema lock; the next maintain rewrites that partition again and ends `done`
- [ ] `status::migration_line`: `waiting` with its size and command, `running` with the partitions done, `failed` with the command; with ClickHouse down the line stays

Harden-phase box: on #2114 (build first, 2026-12-21).
