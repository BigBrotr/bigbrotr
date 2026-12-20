Title: One v0.4 migration per engine adds the statistics, coverage, current-state, import and by_arrival tables with their grants
Type: Feature
Labels: critical
Milestone: v0.4
Lane: store-schema
Depends on: #627

Replaces: #686

**Goal.** One new numbered migration in each engine creates every table that the v0.4 jobs, the import, the chain and the reads need, exactly as `docs/spec/statistics.md` and `docs/spec/data.md` write them, so that the job SQL, the chain step of `by_arrival` and the views have their tables.

**Context.** ClickHouse DDL: the working tables `day_pairs`, `day_events`, `day_new` (`docs/spec/statistics.md#day-job`); the first set `kind_day`, `relay_day`, `relay_kind_month`, `relay_span`, `replication`, `author_kind`, `coverage_span`, `coverage_month`, `author_day`, `active_authors`, `current`, `deletion`, `follows` (with `follows_next`), `relay_list`, `write_relay_span`, `author_relay`, `relay_declared`, and the monthly `overlap`, `seen_only_here`, `replication_month` (with `content_groups`); `imports` (`docs/spec/data.md#small-record`); `by_arrival` (`docs/spec/data.md#locators`: key `(epoch, id8, kind, created_at, pk4)`, synced like the record tables). Each statistics table: `fsync_after_insert = 1`, `fsync_part_directory = 1`, storage policy `derived`; the `sum` tables `non_replicated_deduplication_window = 10000` (`docs/spec/statistics.md#rules`). `retention` (`docs/spec/data.md#transitions`) is created empty with that window, so the token `'retention:<epoch>'` of v0.5 works. Grants: `collect` gets `INSERT` on `by_arrival` and `retention`, `census` none. PostgreSQL: the sequence `import_id MAXVALUE 65535`. The alias columns of `relay` exist since `migrations/postgres/0001_record.sql`. The file takes the next free number when its PR merges.

**Design.** One file per engine, declared `online`; every column with its codec and a `COMMENT`; `SCHEMA.md` regenerated. Out of scope: the views (#692), job SQL, the chain step of `by_arrival` (#v04-store-by-arrival-step).

**Acceptance**
- [ ] `schema::tables_match_data_md` passes with every table above compared with the DDL of `docs/spec/statistics.md` and `docs/spec/data.md`
- [ ] `every_column_names_a_codec`, `list_equals_directory`, `rewriting_alter_is_declared_heavy` and `schema_md_is_fresh` pass with the new files
- [ ] `schema::stats_tables_sync`: `system.tables` shows `fsync_after_insert = 1` and `fsync_part_directory = 1` on every statistics table, on `imports` and on `by_arrival`, and `non_replicated_deduplication_window = 10000` on `author_kind`, `current` and `retention`
- [ ] `schema::v04_grants`: as `collect` an `INSERT` into `by_arrival` and `retention` is acknowledged; as `census` and `reader` it is refused and no row lands (the test's own count)
- [ ] `pg::import_id_bounds`: the 65,536th `nextval('import_id')` fails
- [ ] Part of `docs/EXIT.md#v0.4` row 7: Coverage and statistics
