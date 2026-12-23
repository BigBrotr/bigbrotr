-- The bb.* views of BigBrotr over the files of this folder, for DuckDB. The paths are relative: start DuckDB in the
-- folder that holds this file.
--   duckdb -init views.sql
--   SELECT kind, count(*) AS events FROM bb.event GROUP BY kind ORDER BY events DESC;
-- SCHEMA.md says what each column is, MANIFEST.json what the folder holds.
CREATE SCHEMA IF NOT EXISTS bb;

-- One row per signed event. The lines hold the event alone, so the day it entered and the three marks are NULL. Each
-- column names its table: DuckDB 2.0.1 refuses a macro with a parameter id over a view that names a column id alone.
CREATE OR REPLACE VIEW bb.event AS
SELECT e.id, e.pubkey, e.kind, e.created_at, e.tags, e.content, e.sig, 'full' AS level,
       CAST(strlen(e.content) AS UINTEGER) AS content_bytes, CAST(NULL AS DATE) AS insert_day,
       CAST(NULL AS BOOLEAN) AS deletion_requested, CAST(NULL AS BOOLEAN) AS expired,
       CAST(NULL AS BOOLEAN) AS vanish_requested
FROM read_json('events/**/*.jsonl.zst', format = 'newline_delimited', hive_partitioning = false,
               maximum_object_size = 268435456,
               columns = {id: 'VARCHAR', pubkey: 'VARCHAR', created_at: 'UBIGINT', kind: 'USMALLINT',
                          tags: 'VARCHAR[][]', content: 'VARCHAR', sig: 'VARCHAR'}) AS e;

-- One row per event, canonical relay, method, access and import run. created_at and kind are those of the event: NULL
-- when the folder left the event out, because the installation does not keep its content.
CREATE OR REPLACE VIEW bb.sighting AS
SELECT s.id, any_value(e.created_at) AS created_at, any_value(e.kind) AS kind, s.relay, s.method, s.access,
       s.import_id, make_timestamptz(min(s.first_seen_ms) * 1000) AS first_seen, CAST(NULL AS DATE) AS insert_day
FROM read_json('sightings/**/*.jsonl.zst', format = 'newline_delimited', hive_partitioning = false,
               columns = {id: 'VARCHAR', url: 'VARCHAR', relay: 'VARCHAR', method: 'VARCHAR', access: 'VARCHAR',
                          import_id: 'USMALLINT', first_seen_ms: 'BIGINT'}) AS s
LEFT JOIN bb.event AS e ON e.id = s.id
GROUP BY s.id, s.relay, s.method, s.access, s.import_id;

