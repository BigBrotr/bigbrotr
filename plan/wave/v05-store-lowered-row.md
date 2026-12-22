Title: A lowered row of an event wins over every later copy of it
Type: Feature
Labels: critical
Milestone: v0.5
Lane: store-schema, store, store-ops
Depends on: v04-core-meta-two-tags

**Goal.** The record can hold an event at a lower level for good: no repeated body, import, raised level or `prune --kind` brings its content back.

**Context.** `docs/spec/data.md#marked-level` ("The lowered row"; the DDL that it adds to `events`, `prune_keys` and `repeats`; "A prune by kind keeps it", with the SQL), `docs/spec/data.md#events` (the version rule), `docs/spec/statistics.md#expiration` (the table), `docs/spec/code.md#level-copy`, the `DECISIONS.md` row on `public` mode and marked events, the settled item `events`. Today `ver` lets a later richer row win; the one level copy is by kind (`crates/store/src/writer/level.rs`), and its `uncopied` and `copied` look at the level alone.

**Design.** The schema files are edited in place (`docs/spec/data.md#fold`), and the DDL blocks with them: `events.lowered` before `ver`, the version rule, `kind` and `pubkey` in `prune_keys`, `repeats.lowered_at` and `compacted_at`, the table `expiration`. `LOGICAL_SHA256` (`crates/store/tests/schema/settled.rs`) is pinned again: the `DECISIONS.md` row says so. The level copy gains its second form: for one partition, the rows of the keys of one run in `prune_keys`, `FINAL`, at the lower of their level and the target, with their `ins` and `lowered = 1`, left out when already lowered that far. The form by kind carries `lowered` over and takes the one rule for "copied". Hostile, race and restricted cases: a body of the same id written while the copy runs; two lowered rows of one id; an event at `meta` lowered to `lean` (stays `meta`, lowered). Out of scope: the action (#v05-ops-lower-action).

**Acceptance**
- [ ] `writer::lowered_row_wins`: after an event is lowered from `full` to `lean`, a repeated `full` body with an earlier and one with a later `ins`, and an import leave the `lean` row, with its first `ins`, by `FINAL` and after `OPTIMIZE FINAL`
- [ ] `writer::lowered_poorest_wins`: lowered to `lean`, then to `meta`: `meta`; the other order: `meta`; an event stored `meta` and lowered to `lean`: `meta`; a second run of each copy writes no row
- [ ] `prune::level_keeps_lowered`: unmerged ids with the rows `meta`, `full` and lowered `lean`; `full` and lowered `meta`; `full` and lowered `full`: after `--kind K --to meta`, and after `--to lean`, then a later `full` copy, each is still lowered; an id with no lowered row is not
- [ ] `schema::tables_match_data_md` and `schema::frozen_ddl_hash` pass with the columns, the version rule and the table `expiration`; `schema_md_is_fresh` and `every_column_names_a_codec` pass
- [ ] `prune::keys_have_full_key`: `prune --kind`, `--author` and `--id` fill `kind` and `pubkey`, and their tests pass unchanged
