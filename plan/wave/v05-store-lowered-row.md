Title: A lowered row of an event wins over every later copy of it
Type: Feature
Labels: critical
Milestone: v0.5
Lane: store-schema, store
Depends on: v04-core-meta-two-tags

**Goal.** The record can hold an event at a lower level for good: no repeated body, import, `refetch` or raised level brings its content back.

**Context.** `docs/spec/data.md#marked-level` ("The lowered row"; the DDL that it adds to `events`, `prune_keys` and `repeats`), `docs/spec/data.md#events` (the version rule), `docs/spec/statistics.md#expiration` (the table), `docs/spec/code.md#level-copy`, the `DECISIONS.md` row on `public` mode and marked events, the settled item `events` of `docs/ARCHITECTURE.md`. Today `ver` (`migrations/clickhouse/0001_record.sql`) lets a later richer row win, and the one level copy is by kind (`crates/store/src/writer/level.rs`).

**Design.** The schema files are edited in place (`docs/spec/data.md#fold`), and the DDL blocks of `data.md` with them: `events.lowered` before `ver`, the version rule with it, `kind` and `pubkey` in `prune_keys` (the forms by author, id and import fill them), `repeats.lowered_at`, the table `expiration`. `LOGICAL_SHA256` of `crates/store/tests/schema/settled.rs` is pinned again: this plan is the decision. The level copy gains its second form: for one partition, the rows of the keys of one run in `prune_keys`, `FINAL`, at the lower of their level and the target, with their `ins` and `lowered = 1`, left out when the row is already lowered to that level or below. The form by kind carries `lowered` over. Hostile, race and restricted cases: a body of the same id written by the chain while the copy runs (the lowered row wins); two lowered rows of one id (the poorer wins); an event at `meta` lowered to `lean` (stays `meta`, lowered). Out of scope: who chooses the keys (#v05-ops-prune-marked), the views (no column shows `lowered`).

**Acceptance**
- [ ] `writer::lowered_row_wins`: after an event is lowered from `full` to `lean`, a repeated `full` body with an earlier and one with a later `ins`, an import of the full event and a level copy by kind leave the `lean` row, with its first `ins`, by `FINAL` and after `OPTIMIZE FINAL`
- [ ] `writer::lowered_poorest_wins`: lowered to `lean`, then to `meta`: `meta`; the other order: `meta`; an event stored `meta` and lowered to `lean`: `meta`; a second run of each copy writes no row
- [ ] `schema::tables_match_data_md` and `schema::frozen_ddl_hash` pass with the columns, the version rule and the table `expiration`; `schema_md_is_fresh` and `every_column_names_a_codec` pass
- [ ] `prune::keys_have_full_key`: `prune --author`, `--id` and `--import` fill `kind` and `pubkey`, and their tests pass unchanged
