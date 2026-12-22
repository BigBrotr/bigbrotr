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

-- One row per relay URL, with its state at the cut of the folder.
CREATE OR REPLACE VIEW bb.relay AS
SELECT relay_id, url, relay, network, state, state_reason, health, round_outcome, alias_of, discovered_at,
       discovered_source
FROM read_parquet('relays/*.parquet');

-- One row per closed session: what was asked of which URL, over which window, and how it ended.
CREATE OR REPLACE VIEW bb.session AS
SELECT * FROM read_parquet('sessions/*.parquet');

-- One row per event id that a spot check asked a relay again.
CREATE OR REPLACE VIEW bb.spot_check AS
SELECT id, created_at, kind, relay, session, claim, outcome, asked_at, insert_day
FROM read_parquet('samples/*.parquet');

-- The latest check of each type per canonical relay up to the cut, the checks of its host included.
CREATE OR REPLACE VIEW bb.relay_check_latest AS
WITH checks AS (SELECT host, relay, type, checked_at, status, reason, ms
                FROM read_parquet('checks/*.parquet') WHERE type <> 'live'),
     hosts AS (SELECT DISTINCT host, relay FROM checks WHERE relay IS NOT NULL),
     of_relay AS (SELECT * EXCLUDE (host) FROM checks WHERE relay IS NOT NULL
                  UNION ALL
                  SELECT h.relay, c.* EXCLUDE (host, relay)
                  FROM checks AS c JOIN hosts AS h ON h.host = c.host WHERE c.relay IS NULL),
     latest AS (SELECT * FROM of_relay
                QUALIFY row_number() OVER (PARTITION BY relay, type ORDER BY checked_at DESC, status) = 1)
SELECT c.relay, c.type, c.checked_at AS "at", c.status, c.reason, c.ms, r.health
FROM latest AS c LEFT JOIN read_parquet('relays/*.parquet') AS r ON r.url = c.relay;
