-- The bb.* views of BigBrotr over the files of this folder, for DuckDB. The paths are relative: start DuckDB in the
-- folder that holds this file.
--   duckdb -init views.sql
--   SELECT kind, count(*) AS events FROM bb.event GROUP BY kind ORDER BY events DESC;
-- SCHEMA.md says what each column is, MANIFEST.json what the folder holds. A view of SCHEMA.md that is not in this file
-- needs what no file of the folder has: the state of the instance, its removals or its URL rules.
CREATE SCHEMA IF NOT EXISTS bb;

-- One row per event id. content is NULL unless level = 'full'. Here and in bb.sighting each column names its table:
-- DuckDB 2.0.1 refuses a macro with a parameter id over a view that names a column id alone.
CREATE OR REPLACE VIEW bb.event AS
SELECT e.id, e.pubkey, e.kind, e.created_at, e.tags, e.content, CASE WHEN e.level <> 'meta' THEN e.sig END AS sig,
       e.level, e.content_bytes, e.insert_day, e.deletion_requested, e.expired, e.vanish_requested
FROM read_parquet('events/**/*.parquet', hive_partitioning = false) AS e;

-- One row per event, canonical relay, method, access and import run.
CREATE OR REPLACE VIEW bb.sighting AS
SELECT s.id, s.created_at, any_value(s.kind) AS kind, s.relay, s.method, s.access, s.import_id,
       min(s.first_seen) AS first_seen, min(s.insert_day) AS insert_day
FROM read_parquet('sightings/**/*.parquet', hive_partitioning = false) AS s
GROUP BY s.id, s.created_at, s.relay, s.method, s.access, s.import_id;

