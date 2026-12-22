Title: The schema file gains the working table day_tags and the table facet_day with its bb view
Type: Feature
Labels: critical
Milestone: v0.8
Lane: store-schema
Depends on: #834, v04-schema-catalogue-views

**Goal.** The schema file of ClickHouse, edited in place, gains the two tables that the tag facets of v0.8 need, as the specification writes them.

**Context.** `docs/spec/statistics.md#day-tags` (the working table `day_tags`, policy `derived`, no fsync setting: it is truncated every day), `#facet-day` (the table and what `keys` counts). `facet_month` and the column `day_new.facets` exist from v0.4 (#v04-schema-catalogue, #1989). `bb.facet_day` gives per (facet, day, value) the events and the keys summed over `ins`, with `insert_days`, the number of insert days of the row, and `as_of`.

**Design.** Two `CREATE` statements and one `CREATE OR REPLACE VIEW` in `migrations/clickhouse/0001_record.sql`, each column with a `COMMENT`; `SCHEMA.md` regenerated. `facet_day`: both fsync settings, policy `derived`. The comment of `keys` says the rule in one sentence: keys among the events first stored on the insert day of the row. Ordinary edges: a value of 64 bytes with a tab and a quote reads back unchanged through the view (the surfaces escape it); an empty table gives no row. Out of scope: the pass and the steps.

**Acceptance**
- [ ] `schema::tables_match_data_md` passes with `day_tags` and `facet_day`
- [ ] `views::facet_day_sums_insert_days`: for a value with rows of two insert days (10 events by 4 keys, 2 events by 1 key) the view gives 12 events, 5 keys and `insert_days` 2
- [ ] `schema::stats_tables_sync` shows both fsync settings on `facet_day` and none on `day_tags`, and `schema_md_is_fresh` passes
