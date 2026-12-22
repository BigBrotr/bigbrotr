Title: The schema file gains relay_first, restricted_served, gone_month and relay_census_day with their bb views, the working table holder_groups, and the summary views of delay, lag and retention
Type: Feature
Labels: critical
Milestone: v0.5
Lane: store-schema
Depends on: #727, #728, #743, v04-schema-questions

**Goal.** The schema file of ClickHouse, edited in place, gains the four tables of the questions q-108 to q-145 that belong to v0.5, the working table of `holder_month` and the views that give their rows and three summaries, as the specification writes them.

**Context.** DDL: `docs/spec/statistics.md#relay-first`, `#restricted-served`, `#gone-month`, `#relay-census-day`, and the working table `holder_groups` (`#holder-month`). Views: `bb.relay_first`, `bb.restricted_served`, `bb.gone_month`, `bb.relay_census_day` (the row `bb.<statistics table>` of `docs/spec/data.md#views`), and `bb.delay_summary`, `bb.relay_lag_summary`, `bb.retention_horizon` (`docs/spec/statistics.md#summary-views`). `relay_reach` moves to this stage with #884. `bb.relay` gains `software` and `version` (`docs/spec/data.md#views`). The second statistics set and `relay_removal_month`: #727; `docs` with `facts`: #728.

**Design.** New `CREATE` statements in `migrations/clickhouse/0001_record.sql`, each column with a `COMMENT`; `CREATE OR REPLACE VIEW` for the seven views; `SCHEMA.md` regenerated. The four tables: both fsync settings, policy `derived`; `holder_groups`: policy `derived`, no fsync setting. `bb.retention_horizon` takes, per canonical relay and access (the address of `retention` mapped through the relay map), the `retention` row with the largest `t_min` among the rows of the latest audit day, and the declared retention from the `facts` of the document of the latest `nip11` row of `relay_latest`. `bb.delay_summary` joins `delay_first` with `kind_day` per month and kind. Ordinary edges: a relay with no horizon (no row), a relay with no document (`declared` NULL), a month with no live arrival (`events_live` 0 and NULL buckets). Out of scope: every job, the documents.

**Acceptance**
- [ ] `schema::tables_match_data_md` passes with the four tables and `holder_groups`, and `schema::stats_tables_sync` shows both fsync settings on the four and none on `holder_groups`
- [ ] `views::v05_question_views_exact`: on a fixture with two insert days per table, each of the four table views gives one row per key with the sums over `ins`, the relay as URL, and `as_of`
- [ ] `views::retention_horizon_latest`: for a relay with two audit days and two windows on the last, the view gives the row with the newest horizon of the last day, `horizon_s` = `at` − `t_min`, and the declared retention of its document; a relay with no `retention` row has no row
- [ ] `views::delay_summary_denominator`: for a month and kind with 10 events in `kind_day` and 6 in `delay_first`, the view gives `events` 10, `events_live` 6 and the bounds of the buckets of the nearest-rank median and 95th percentile of the 6; `bb.relay` gives the `software` and `version` of the latest NIP-11 document of a relay, and NULL with no document
- [ ] `schema_md_is_fresh` passes
