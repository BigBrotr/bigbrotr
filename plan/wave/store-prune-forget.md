Title: The dedupe map forgets the ids of a prune's removed months, and the epoch sealed after the forget writes the prune id in batch.pruned
Type: Task
Labels: critical, correctness
Milestone: v0.3
Lane: store-schema, store

**Goal.** Store gives collect the read of the `prune_log` rows that removed bodies, a map that forgets their ids, and a chain that writes the newest prune on the `batch` row.

**Context.** The `Spec conflict:` of PR #1493 (#664). Decision: the `DECISIONS.md` row "A prune that removes bodies is acknowledged by collect". Spec: docs/spec/collect.md#prune-forget (steps 1 to 3), docs/spec/flow.md#epoch (step 5). Code: `Map::expire` and `Item::Watermark` (the patterns), the `batch` insert in `crates/store/src/pg/mod.rs`.

**Design.** A PostgreSQL migration adds `batch.pruned bigint NOT NULL DEFAULT 0`; the same PR adds it to the DDL of data.md (`schema::tables_match_data_md` compares them). `dedupe::removed(store, after) -> Vec<Removal { id, months }>`: one read of `prune_log FINAL`, form `months`, step 3 or `done`, `id > after`, as the user `collect`. `Map::forget(months)`: one pass that removes every entry whose `created_at` month is in `months` (0 = before 2020), of every fill rule, and every window that lies inside them. `Item::Pruned(id)`: the epoch sealed next takes the highest id received, a sent-again epoch keeps its value, and the writer writes it in the `batch` row; an import writes 0. Cases: a forgotten id of an open epoch; a `Pruned` while the chain is in flight. Out of scope: when collect reads and forgets (#collect-prune-forget), the wait of the prune (#prune-waits-for-collect), the forms by key (their release).

**Acceptance**
- [ ] `dedupe::forget_removed_months`: entries of 2019-06, 2024-11, 2024-12 and 2025-01 by every fill rule (arrival, stray, window, skipped); after `forget([0, 202411, 202412])` `lookup` is `Unsure` and `enter` is `New` for each id before 2025, `Known` for 2025-01; a window inside 2024-12 has no local set; the start window stays. Oracle: `toYYYYMM(toDateTime(created_at))` of ClickHouse for each id.
- [ ] `dedupe::removed_rows`: as `collect`, rows at step 0 and 2 give nothing, rows at step 3 and `done` give their months, `id > after` holds, and a second version of a row gives one `Removal`.
- [ ] `chain::pruned_in_batch` on the engines: `Pruned(7)` between two copies: the epoch of the second copy has a `batch` row with `pruned` 7, and every earlier row has 0; later rows keep 7; `Pruned(5)` after it leaves 7.
- [ ] Fault injection, in `chain::pruned_in_batch`: the PostgreSQL transaction of that epoch fails once; the epoch sent again commits with `pruned` 7, and no `batch` row has a lower value after a higher one.
- [ ] `migrate` creates `batch.pruned`, and `schema::tables_match_data_md` passes with the column in docs/spec/data.md#postgresql.
