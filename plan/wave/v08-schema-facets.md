Title: The schema file gains the working table day_tags and the table facet_day with its bb view
Type: Feature
Labels: critical
Milestone: v0.8
Lane: store-schema
Depends on: #834, v04-schema-questions-views

**Goal.** The schema file of ClickHouse, edited in place, gains the two tables that the tag facets of v0.8 need, as the specification writes them, and the view that gives the keys of a day as two bounds.

**Context.** `docs/spec/statistics.md#day-tags` (the working table `day_tags`, policy `derived`, no fsync setting: it is made new every day), `#facet-day` (the table; `keys` is a distinct count inside one insert day and does not add up), `#view-names`. `facet_month` and the column `day_new.facets` exist from v0.4. `bb.facet_day` gives per (facet, day, value): `events` (the sum over `ins`; NULL in the row of the left-out values), `uses` (the same sum, also in that row), `keys_min` (the largest `keys` of one insert day), `keys_max` (the sum over the insert days), `insert_days`, `as_of`; `value` and both `keys` columns are NULL in the row of the left-out values. `bb.facet_month` gets `uses` and the NULL `value` the same way.

**Design.** Two `CREATE` statements and `CREATE OR REPLACE VIEW` in `migrations/clickhouse/0001_record.sql`, each column with a `COMMENT`; `SCHEMA.md` regenerated. `facet_day`: both fsync settings, policy `derived`. `level_raise::Table` (`crates/store/src/pg/rows/level_raise.rs`) gains `facet_day`, which a raise of a kind from `meta` marks (`docs/spec/statistics.md#level-raise`). Ordinary edges: a value of 64 characters with a tab and a quote reads back unchanged through the view; an empty table gives no row. Out of scope: the pass and the steps.

**Acceptance**
- [ ] `schema::tables_match_data_md` passes with `day_tags` and `facet_day`
- [ ] `views::facet_day_key_bounds`: for a value with rows of two insert days (10 events by 4 keys, 2 events by 1 key) the view gives 12 events, `keys_min` 4, `keys_max` 5 and `insert_days` 2; for the row of the left-out values it gives NULL `value`, NULL `events`, the `uses`, and NULL for both `keys` columns
- [ ] `schema::stats_tables_sync` shows both fsync settings on `facet_day` and none on `day_tags`, and `schema_md_is_fresh` passes
- [ ] `pg::level_raise_facet_day`: `level_raise::put` writes a row of the table `facet_day`, and it reads back with its kind and state
