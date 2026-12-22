Title: The bb views of seen_day, facet_month, the author and holder tables, relay_list_stats and headline_log read their tables exactly, with the replication summary and the kind registry beside each kind
Type: Feature
Labels: critical
Milestone: v0.4
Lane: store-schema
Depends on: v04-schema-questions, #692

**Goal.** Each new statistics table of v0.4 has its `bb.*` view, and the summaries that the specification names as views exist, so that the query core and a SQL reader get the same exact rows.

**Context.** `docs/spec/data.md#views` (the row `bb.<statistics table>` and the new rows), `docs/spec/statistics.md#summary-views`, `#reads`. Views: `bb.seen_day`, `bb.facet_month`, `bb.author_volume_month` (sums the rows of a key and gives `top10`, `top100`, `top1000` from `top`), `bb.author_cohort`, `bb.author_dist` (both sum their chunks), `bb.holder_month` (sums the slices, with the kind-less coverage of the month), `bb.relay_cover`, `bb.relay_list_stats` (the relay as URL in class `relay`), `bb.headline_log`, `bb.replication_summary`; `bb.kind_day` gains `name`, `nip`, `family`; `bb.overlap` gains `covered_share_a`, `covered_share_b`; `bb.author_relay` gains `first_insert_day`. The views of #692 are the pattern.

**Design.** `CREATE OR REPLACE VIEW` statements in the schema file, each with a `COMMENT` that says what a row counts and its `as_of`; `SCHEMA.md` regenerated. Each view carries the names and types of the documents (`docs/spec/statistics.md#view-names`): `month`, `insert_day` and `as_of` as `Date`, a bucket as its two bounds, NULL for a marker value. A view of a table with `ins` in the key sums over `ins` and reads with `FINAL`; a view of a monthly or whole table groups by the key. `bb.kind_day` joins `kinds` with a left join, so a kind with no row reads the family `other`. Ordinary edges: an empty table gives no row, never a row of zeros; a month with one `cover` row has the cumulative share 1. Out of scope: the documents of the query core, the DuckDB macros of the export.

**Acceptance**
- [ ] `views::v04_question_views_exact`: on a fixture with two slices, two chunks and two insert days per table, each view gives one row per key with the sums, and its `as_of`
- [ ] `views::replication_summary_equals_histogram`: for a month and kind with a known histogram (events on 1, 2 and 7 relays) the view gives the events, the mean, the nearest-rank median and 90th percentile and the share on one relay, each equal to the value by hand
- [ ] `views::relay_cover_cumulates`: the cumulative share of the last position is 1, and the smallest position that reaches half equals the direct count on the fixture
- [ ] `views::kind_day_names_kinds`: a kind of the registry reads its name, NIP and family, and a kind with no row reads `other`; `bb.author_relay` gives for an (author, relay) with rows of two insert days the smaller one as `first_insert_day`
- [ ] `schema_md_is_fresh` passes
