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

-- One row per relay URL, with its state at the cut of the folder.
CREATE OR REPLACE VIEW bb.relay AS
SELECT relay_id, url, relay, network, state, state_reason, health, round_outcome, alias_of, discovered_at,
       discovered_source, software, version
FROM read_parquet('relays/*.parquet');

-- One row per closed session: what was asked of which URL, over which window, and how it ended.
CREATE OR REPLACE VIEW bb.session AS
SELECT * FROM read_parquet('sessions/*.parquet');

-- One row per event that an audit found gone from inside the retained range of a relay, or back on it.
CREATE OR REPLACE VIEW bb.transition AS
SELECT id, created_at, relay, change, observed_at, session FROM read_parquet('transitions/*.parquet');

-- One row per audit session that found a horizon of a relay.
CREATE OR REPLACE VIEW bb.retention AS
SELECT relay, access, observed_at, session, t_from, t_min, gone_events FROM read_parquet('retention/*.parquet');

-- One row per event id that a spot check asked a relay again.
CREATE OR REPLACE VIEW bb.spot_check AS
SELECT id, created_at, kind, relay, session, claim, outcome, asked_at, insert_day
FROM read_parquet('samples/*.parquet');

-- The latest check of each type per canonical relay up to the cut, the checks of its host included.
CREATE OR REPLACE VIEW bb.relay_check_latest AS
WITH checks AS (SELECT host, url, relay, type, port, checked_at, status, reason, ms
                FROM read_parquet('checks/*.parquet') WHERE type <> 'live'),
     -- an ssl row is of the wss relays of its port; the one with no port of the relays with no public certificate. The
     -- port is the digits before the path or the end: the last group of an IPv6 host has a bracket after it
     hosts AS (SELECT DISTINCT c.host, c.relay,
                      CASE WHEN r.network = 'clearnet' AND c.url LIKE 'wss://%'
                           THEN coalesce(TRY_CAST(regexp_extract(c.url, '^wss://[^/]*:([0-9]+)(?:/|$)', 1)
                                                  AS INTEGER), 443) END AS tls_port
               FROM checks AS c LEFT JOIN read_parquet('relays/*.parquet') AS r ON r.url = c.url
               WHERE c.relay IS NOT NULL),
     of_relay AS (SELECT * EXCLUDE (host, url, port) FROM checks WHERE relay IS NOT NULL
                  UNION ALL
                  SELECT h.relay, c.* EXCLUDE (host, url, port, relay)
                  FROM checks AS c JOIN hosts AS h ON h.host = c.host
                  WHERE c.relay IS NULL AND (c.type <> 'ssl' OR c.port IS NOT DISTINCT FROM h.tls_port)),
     latest AS (SELECT * FROM of_relay
                QUALIFY row_number() OVER (PARTITION BY relay, type ORDER BY checked_at DESC, status) = 1)
SELECT c.relay, c.type, c.checked_at, c.status, c.reason, c.ms, r.health
FROM latest AS c LEFT JOIN read_parquet('relays/*.parquet') AS r ON r.url = c.relay;

-- The lookup views, each a macro with the parameters of the view: FROM bb.event_by_id(id := '...'). They read every
-- file of the table: a folder has no index.
CREATE OR REPLACE MACRO bb.event_by_id(id) AS TABLE
SELECT e.* FROM bb.event AS e WHERE e.id = lower(id);

CREATE OR REPLACE MACRO bb.sightings_of(id) AS TABLE
SELECT s.id, s.relay, s.method, s.access, s.import_id, s.first_seen,
       -- a created_at from year 10000 on has no delay that fits: NULL
       CASE WHEN s.method = 'live' AND s.import_id IS NULL AND s.created_at < 253402300800
            THEN epoch_ms(s.first_seen) - CAST(s.created_at AS BIGINT) * 1000 END AS delay_ms
FROM bb.sighting AS s WHERE s.id = lower(id);

CREATE OR REPLACE MACRO bb.events_of(author, kinds) AS TABLE
SELECT e.* FROM bb.event AS e
WHERE e.pubkey = lower(author) AND (len(kinds) = 0 OR list_contains(kinds, e.kind))
ORDER BY e.created_at DESC, e.id;

CREATE OR REPLACE MACRO bb.feed(kind) AS TABLE
SELECT e.* FROM (
  -- a page that ends inside a second holds the highest ids of it, as on the instance
  SELECT p.* FROM bb.event AS p WHERE p.kind = kind ORDER BY p.created_at DESC, p.id DESC LIMIT 100) AS e
ORDER BY e.created_at DESC, e.id;

-- The tags that NIP-01 indexes: a name of one letter, with a value.
CREATE OR REPLACE MACRO bb.tagged(name, value) AS TABLE
SELECT e.id, e.kind, e.pubkey, e.created_at FROM bb.event AS e
WHERE regexp_full_match(name, '[A-Za-z]') AND len(list_filter(e.tags, lambda t: t[1] = name AND t[2] = value)) > 0;
