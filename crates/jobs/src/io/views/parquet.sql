-- The bb.* views of BigBrotr over the files of this folder, for DuckDB. The paths are relative: start DuckDB in the
-- folder that holds this file.
--   duckdb -init views.sql
--   SELECT kind, count(*) AS events FROM bb.event GROUP BY kind ORDER BY events DESC;
-- SCHEMA.md says what each column is, MANIFEST.json what the folder holds.
CREATE SCHEMA IF NOT EXISTS bb;

-- One row per event id. content is NULL unless level = 'full'.
CREATE OR REPLACE VIEW bb.event AS
SELECT id, pubkey, kind, created_at, tags, content, CASE WHEN level <> 'meta' THEN sig END AS sig, level,
       content_bytes, insert_day, deletion_requested, expired, vanish_requested
FROM read_parquet('events/**/*.parquet', hive_partitioning = false);

-- One row per event, canonical relay, method, access and import run.
CREATE OR REPLACE VIEW bb.sighting AS
SELECT id, created_at, any_value(kind) AS kind, relay, method, access, import_id, min(first_seen) AS first_seen,
       min(insert_day) AS insert_day
FROM read_parquet('sightings/**/*.parquet', hive_partitioning = false)
GROUP BY id, created_at, relay, method, access, import_id;

