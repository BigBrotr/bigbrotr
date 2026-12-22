Title: The schema file gains seen_day, facet_month, the author and holder tables and relay_list_stats, the record table headline_log, and the table kinds that migrate fills from the kind registry
Type: Feature
Labels: critical
Milestone: v0.4
Lane: store-schema
Depends on: #1989, v04-core-kind-registry

**Goal.** The one schema file of ClickHouse, edited in place (`docs/spec/data.md#fold`), gains the tables of the questions q-108 to q-145 that belong to v0.4, exactly as the specification writes them, and `migrate` keeps `kinds` equal to the shipped file.

**Context.** DDL: `seen_day`, `facet_month`, `author_volume_month` with its working table `author_month_work`, `author_cohort`, `author_dist`, `holder_month`, `relay_list_stats` (`docs/spec/statistics.md#seen-day` to `#relay-list-stats`; the month columns are `Date`, `docs/spec/data.md#conventions`); `headline_log` (`docs/spec/data.md#small-record`: a record table, policy `record`, a codec on every column); `kinds` (`docs/spec/data.md#kind-registry`). The columns `day_pairs.la`, `day_events.pubkey`, `day_events.lr`, `day_new.facets` and the two author counts of `relay_declared` come with #1989, which builds those tables as the specification writes them. `<table>_next` tables are made by the jobs runner.

**Design.** New `CREATE` statements in `migrations/clickhouse/0001_record.sql`, each column with a `COMMENT`; `SCHEMA.md` regenerated. Each statistics table: `fsync_after_insert = 1`, `fsync_part_directory = 1`, policy `derived`. The user step of `migrate` writes `kinds` from `core::kinds` at every run, ranges written out: after it the table holds exactly the kinds of the file, also when the file lost a kind. Grants: `reader` reads every table through `bb`; `collect` and `census` get no `INSERT`. `level_raise::Table` (`crates/store/src/pg/rows/level_raise.rs`) gains `facet_month`, which every raise of a kind marks; the module text of that file and the comments of `level_raise` in the PostgreSQL schema file and in `docs/spec/data.md#postgresql` say "a level raise of a kind" and name `docs/spec/statistics.md#level-raise` for the tables. Ordinary edges: a second `migrate` run with the same file changes no row. Out of scope: the views (#v04-schema-questions-views), every job.

**Acceptance**
- [ ] `schema::tables_match_data_md` passes with the ten tables compared with the DDL of `docs/spec/statistics.md` and `docs/spec/data.md`
- [ ] `every_column_names_a_codec` passes with `headline_log`, and `schema::stats_tables_sync` shows both fsync settings on the seven statistics tables and on `headline_log`, and none on the working table `author_month_work`
- [ ] `migrate::kinds_rows_equal_file`: after `migrate` the rows of `kinds` equal `core::kinds` kind by kind with ranges written out; after a build whose file lost one kind and moved another to a new family, a second `migrate` leaves exactly the kinds of that file
- [ ] `schema::v04_question_grants`: as `collect`, `census` and `reader` an `INSERT` into `headline_log` and into `seen_day` is refused and no row lands; as `reader` a `SELECT` on each new table answers
- [ ] `pg::level_raise_facet_month`: `level_raise::put` writes a row of the table `facet_month`, and it reads back with its kind and state
