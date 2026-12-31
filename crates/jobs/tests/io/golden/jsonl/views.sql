-- The bb.* views of BigBrotr over the files of this folder, for DuckDB. Start DuckDB in the folder that holds this file:
--   duckdb -init views.sql
--   SELECT kind, count(*) AS events FROM bb.event GROUP BY kind ORDER BY events DESC;
-- A folder and the ones that were exported after it read as one, at the cut of the newest:
--   SET VARIABLE folders = ['../2026-12-09', '.'];
-- SCHEMA.md says what each column is, MANIFEST.json what the folder holds. A view of the installation that is not in
-- this file needs what no file of the folder has: the state of the instance, its removals or its URL rules.
CREATE SCHEMA IF NOT EXISTS bb;
-- What the views share.
CREATE SCHEMA IF NOT EXISTS folder;

-- The folders that the views read, as paths from where DuckDB runs. Each read of a view looks at the list again.
SET VARIABLE folders = coalesce(getvariable('folders'), ['.']);

CREATE OR REPLACE MACRO folder.list() AS
  list_distinct(list_transform(getvariable('folders'), lambda f: rtrim(f, '/')));
CREATE OR REPLACE MACRO folder.one() AS len(folder.list()) = 1;
CREATE OR REPLACE MACRO folder.files(name) AS list_transform(folder.list(), lambda f: f || '/' || name);
-- The folder of a file of the table name, as the search for files writes it.
CREATE OR REPLACE MACRO folder.path(file, name) AS
  regexp_replace(file, '(^|[/\\]+)' || name || '([/\\]+month=[^/\\]+)?[/\\]+part-[^/\\]+$', '');

-- The name is a pattern, so the search writes the folder of a manifest as it writes the one of a table: also of one that
-- the list names in two ways, whose rows would count twice. Several folders are one record when each holds what came after
-- another of them, or all of an installation: the rows of a folder that is not in the list are in none of the others.
CREATE OR REPLACE VIEW folder.manifest AS
WITH hashed AS (SELECT b.filename, sha256(b.content) AS sha256 FROM read_blob(folder.files('MANIFEST.jso[n]')) AS b)
SELECT regexp_replace(m.filename, '(^|[/\\]+)MANIFEST\.json$', '') AS path, m.created_ms,
       CASE WHEN m.format IS DISTINCT FROM 'bigbrotr.export/1'
            THEN error(concat(m.filename, ' has the format ', m.format, ', and these views read bigbrotr.export/1'))
            WHEN count(*) OVER (PARTITION BY m.filename) > 1
            THEN error(concat('the variable folders names the folder of ', m.filename, ' in two ways'))
            WHEN NOT folder.one() AND m.cut.base_sha256 NOT IN (SELECT h.sha256 FROM hashed AS h)
            THEN error(concat(m.filename, ' holds the rows after ', m.cut.after, ', and the variable folders does not ',
                              'name the folder of the rows before: its MANIFEST.json has the SHA-256 ', m.cut.base_sha256))
            WHEN min(m.source.npub) FILTER (WHERE m.cut.base_sha256 IS NULL) OVER ()
                 <> max(m.source.npub) FILTER (WHERE m.cut.base_sha256 IS NULL) OVER ()
            THEN error('the variable folders names folders of two installations: read those of each alone')
            ELSE m.cut.as_of END AS as_of
FROM read_json(folder.files('MANIFEST.jso[n]'), filename = true, maximum_object_size = 67108864,
               columns = {format: 'VARCHAR', created_ms: 'BIGINT', source: 'STRUCT(npub VARCHAR)',
                          cut: 'STRUCT(as_of DATE, "after" DATE, base_sha256 VARCHAR)'}) AS m;

-- The newest folder: of two with one cut, the later export.
CREATE OR REPLACE VIEW folder.cut AS
SELECT max(m.as_of) AS as_of, arg_max(m.path, (m.as_of, m.created_ms, m.path)) AS newest FROM folder.manifest AS m;

-- One row per relay URL, with its state at the cut of the newest folder that has it. In a public folder a URL that ends in
-- /… stands for each secret path of the host: they are one relay, their own before the canonical one of an alias.
CREATE OR REPLACE VIEW bb.relay AS
SELECT r.relay_id, r.url, r.relay, r.network, r.state, r.state_reason, r.health, r.round_outcome, r.alias_of,
       r.discovered_at, r.discovered_source, r.software, r.version
FROM read_parquet(folder.files('relays/*.parquet'), filename = true) AS r
JOIN folder.manifest AS m ON m.path = folder.path(r.filename, 'relays')
QUALIFY row_number() OVER (PARTITION BY r.url ORDER BY m.as_of DESC, m.created_ms DESC, m.path DESC,
                                       r.relay <> r.url, r.relay_id) = 1;

-- The canonical relay of a URL. The rows of a URL that ends in /… say it alone, because its relays can differ.
CREATE OR REPLACE VIEW folder.canonical AS
SELECT r.url, r.relay FROM bb.relay AS r WHERE NOT suffix(r.url, '/…');

CREATE OR REPLACE VIEW folder.event_row AS
SELECT e.id, e.pubkey, e.kind, e.created_at, e.tags, e.content, e.sig, 'full' AS level,
       CAST(strlen(e.content) AS UINTEGER) AS received_bytes, CAST(NULL AS DATE) AS insert_day,
       CAST(NULL AS BOOLEAN) AS deletion_requested, CAST(NULL AS BOOLEAN) AS expired,
       CAST(NULL AS BOOLEAN) AS vanish_requested
FROM read_json(folder.files('events/**/*.jsonl.zst'), format = 'newline_delimited', hive_partitioning = false,
               maximum_object_size = 268435456,
               columns = {id: 'VARCHAR', pubkey: 'VARCHAR', created_at: 'UBIGINT', kind: 'USMALLINT',
                          tags: 'VARCHAR[][]', content: 'VARCHAR', sig: 'VARCHAR'}) AS e;

-- One row per signed event. The lines hold the event alone, so the day it entered and the three marks are NULL. Each
-- column names its table: DuckDB 2.0.1 refuses a macro with a parameter id over a view that names a column id alone.
CREATE OR REPLACE VIEW bb.event AS
SELECT e.* FROM folder.event_row AS e WHERE folder.one()
UNION ALL
SELECT DISTINCT ON (e.id) e.* FROM folder.event_row AS e WHERE NOT folder.one();

-- One row per event, canonical relay, method, access and import run. The newest folder says the canonical relay of a URL.
CREATE OR REPLACE VIEW bb.sighting AS
SELECT s.id, any_value(s.created_at) AS created_at, any_value(s.kind) AS kind, coalesce(r.relay, s.relay) AS relay,
       s.method, s.access, s.import_id, make_timestamptz(min(s.first_seen_ms) * 1000) AS first_seen,
       CAST(NULL AS DATE) AS insert_day
FROM read_json(folder.files('sightings/**/*.jsonl.zst'), format = 'newline_delimited', hive_partitioning = false,
               columns = {id: 'VARCHAR', created_at: 'UBIGINT', kind: 'USMALLINT', url: 'VARCHAR', relay: 'VARCHAR',
                          method: 'VARCHAR', access: 'VARCHAR', import_id: 'USMALLINT', first_seen_ms: 'BIGINT'}) AS s
LEFT JOIN folder.canonical AS r ON r.url = s.url
GROUP BY s.id, coalesce(r.relay, s.relay), s.method, s.access, s.import_id;

-- One row per closed session: what was asked of which URL, over which window, and how it ended.
CREATE OR REPLACE VIEW folder.session_row AS SELECT s.* FROM read_parquet(folder.files('sessions/*.parquet')) AS s;
CREATE OR REPLACE VIEW bb.session AS
SELECT s.* FROM folder.session_row AS s WHERE folder.one()
UNION ALL
SELECT DISTINCT ON (s.relay_id, s.method, s.id) s.* FROM folder.session_row AS s
WHERE (SELECT NOT folder.one() AND c.as_of IS NOT NULL FROM folder.cut AS c);

-- One row per event that a session found gone from inside the retained range of a relay, or back on it.
CREATE OR REPLACE VIEW bb.transition AS
SELECT DISTINCT t.id, t.created_at, coalesce(r.relay, t.relay) AS relay, t.change, t.observed_at, t.ended, t.session
FROM read_parquet(folder.files('transitions/*.parquet')) AS t LEFT JOIN folder.canonical AS r ON r.url = t.relay;

-- One row per horizon that an audit session found on a relay. `kind`: the one kind that `kinds_skipped` leaves out.
CREATE OR REPLACE VIEW bb.retention AS
SELECT DISTINCT coalesce(r.relay, h.relay) AS relay, h.access, h.observed_at, h.ended, h.session, h.t_from, h.t_min,
       h.gone_events,
       CASE WHEN list_sum([k.last - k.first + 1 FOR k IN h.kinds_skipped]) = 65535
            THEN CAST(CASE WHEN h.kinds_skipped[1].first = 1 THEN 0 ELSE h.kinds_skipped[1].last + 1 END AS USMALLINT) END AS kind,
       h.kinds_skipped
FROM read_parquet(folder.files('retention/*.parquet')) AS h LEFT JOIN folder.canonical AS r ON r.url = h.relay;

-- One row per event id that a spot check asked a relay again.
CREATE OR REPLACE VIEW bb.spot_check AS
SELECT DISTINCT s.id, s.created_at, s.kind, coalesce(r.relay, s.relay) AS relay, s.session, s.claim, s.outcome,
       s.asked_at, s.insert_day
FROM read_parquet(folder.files('samples/*.parquet')) AS s LEFT JOIN folder.canonical AS r ON r.url = s.relay;

-- The latest check of each type per canonical relay up to the cut, the checks of its host included. A nip11 or an ssl that
-- the installation held back leaves the one before it, as in relay_latest of the instance.
CREATE OR REPLACE VIEW bb.relay_check_latest AS
WITH checks AS (SELECT c.host, c.url, coalesce(r.relay, c.relay) AS relay, c.type, c.port, c.checked_at, c.status,
                       c.reason, c.ms
                FROM read_parquet(folder.files('checks/*.parquet')) AS c
                LEFT JOIN folder.canonical AS r ON r.url = c.url
                WHERE c.type <> 'live' AND NOT (c.type IN ('nip11', 'ssl') AND c.status = 'skip'
                                                AND c.reason IS NOT DISTINCT FROM 'monitor')),
     -- an ssl row is of the wss relays of its port; the one with no port of the relays with no public certificate. The
     -- port is the digits before the path or the end: the last group of an IPv6 host has a bracket after it
     hosts AS (SELECT DISTINCT c.host, c.relay,
                      CASE WHEN r.network = 'clearnet' AND c.url LIKE 'wss://%'
                           THEN coalesce(TRY_CAST(regexp_extract(c.url, '^wss://[^/]*:([0-9]+)(?:/|$)', 1)
                                                  AS INTEGER), 443) END AS tls_port
               FROM checks AS c LEFT JOIN bb.relay AS r ON r.url = c.url
               WHERE c.relay IS NOT NULL),
     of_relay AS (SELECT * EXCLUDE (host, url, port) FROM checks WHERE relay IS NOT NULL
                  UNION ALL
                  SELECT h.relay, c.* EXCLUDE (host, url, port, relay)
                  FROM checks AS c JOIN hosts AS h ON h.host = c.host
                  WHERE c.relay IS NULL AND (c.type <> 'ssl' OR c.port IS NOT DISTINCT FROM h.tls_port)),
     latest AS (SELECT * FROM of_relay
                QUALIFY row_number() OVER (PARTITION BY relay, type ORDER BY checked_at DESC, status) = 1)
SELECT c.relay, c.type, c.checked_at, c.status, c.reason, c.ms, r.health
FROM latest AS c LEFT JOIN bb.relay AS r ON r.url = c.relay;

-- The counts of the whole installation, whatever the filter of the folder. Those of a later folder have the ones of an
-- earlier folder in them, so the newest folder alone gives them.
CREATE OR REPLACE MACRO folder.stats(of) AS TABLE
SELECT s.* EXCLUDE (filename) FROM read_parquet(folder.files('stats/' || of || '/*.parquet'), filename = true) AS s
WHERE folder.path(s.filename, 'stats.' || of) = (SELECT c.newest FROM folder.cut AS c);

CREATE OR REPLACE VIEW bb.delay_first AS SELECT * FROM folder.stats('delay_first');
CREATE OR REPLACE VIEW bb.kind_day AS SELECT * FROM folder.stats('kind_day');
CREATE OR REPLACE VIEW bb.relay_first AS SELECT * FROM folder.stats('relay_first');
CREATE OR REPLACE VIEW bb.relay_lag AS SELECT * FROM folder.stats('relay_lag');
CREATE OR REPLACE VIEW bb.relay_removal_month AS SELECT * FROM folder.stats('relay_removal_month');
CREATE OR REPLACE VIEW bb.replication AS SELECT * FROM folder.stats('replication');
CREATE OR REPLACE VIEW bb.restricted_served AS SELECT * FROM folder.stats('restricted_served');

-- One relay by one of its URLs, or each one with '': FROM bb.relay_day(relay := 'wss://relay.example').
CREATE OR REPLACE MACRO folder.is_of(canonical, asked) AS
  asked = '' OR canonical = asked OR canonical IN (SELECT c.relay FROM folder.canonical AS c WHERE c.url = asked);
CREATE OR REPLACE VIEW folder.relay_day AS SELECT * FROM folder.stats('relay_day');
CREATE OR REPLACE MACRO bb.relay_day(relay) AS TABLE
SELECT s.* FROM folder.relay_day AS s WHERE folder.is_of(s.relay, relay);
CREATE OR REPLACE VIEW folder.relay_kind_month AS SELECT * FROM folder.stats('relay_kind_month');
CREATE OR REPLACE MACRO bb.relay_kind_month(relay) AS TABLE
SELECT s.* FROM folder.relay_kind_month AS s WHERE folder.is_of(s.relay, relay);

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
