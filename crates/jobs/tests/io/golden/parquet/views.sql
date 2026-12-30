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
SELECT e.id, e.pubkey, e.kind, e.created_at, e.tags, e.content, CASE WHEN e.level <> 'meta' THEN e.sig END AS sig,
       e.level, e.received_bytes, e.insert_day, e.deletion_requested, e.expired, e.vanish_requested,
       folder.path(e.filename, 'events') AS path
FROM read_parquet(folder.files('events/**/*.parquet'), hive_partitioning = false, filename = true) AS e;

-- The requests to delete and to vanish of the folders, also those outside the filter, which no other view shows.
CREATE OR REPLACE VIEW folder.request_row AS
SELECT q.kind, q.pubkey, q.created_at, q.tags FROM folder.event_row AS q WHERE q.kind IN (5, 62)
UNION ALL
SELECT o.kind, o.pubkey, o.created_at, o.tags FROM read_parquet(folder.files('requests/*.parquet')) AS o;

-- The value of the first tag of a name. A parameter here has the name of no column: DuckDB would take one for the other.
CREATE OR REPLACE MACRO folder.tag(list, named) AS list_filter(list, lambda t: t[1] = named)[1][2];
-- The coordinate of a replaceable event, as an a tag names it.
CREATE OR REPLACE MACRO folder.coordinate(k, author, list) AS
  CASE WHEN k IN (0, 3) OR k BETWEEN 10000 AND 19999 THEN concat(k, ':', author, ':')
       WHEN k BETWEEN 30000 AND 39999 THEN concat(k, ':', author, ':', folder.tag(list, 'd')) END;

-- The events of several folders. An id that is in more than one has the row of the newest and its first insert day. The
-- marks of a folder end at its cut, so the requests of the later folders add theirs, and the newest cut is the time that
-- an expiration is measured against.
CREATE OR REPLACE VIEW folder.event AS
WITH twice AS (SELECT e.id, min(e.insert_day) AS insert_day, arg_max(e.path, (m.as_of, m.created_ms, m.path)) AS path
               FROM folder.event_row AS e JOIN folder.manifest AS m ON m.path = e.path
               GROUP BY e.id HAVING count(*) > 1),
     request AS (SELECT q.kind, q.pubkey, q.created_at AS asked, unnest(q.tags) AS tag
                 FROM folder.request_row AS q),
     deleted AS (SELECT DISTINCT q.pubkey, q.tag[2] AS target FROM request AS q
                 WHERE q.kind = 5 AND q.tag[1] = 'e' AND regexp_full_match(q.tag[2], '[0-9a-f]{64}')),
     deleted_up_to AS (SELECT q.pubkey, q.tag[2] AS target, max(q.asked) AS asked FROM request AS q
                       WHERE q.kind = 5 AND q.tag[1] = 'a' GROUP BY ALL),
     vanished AS (SELECT q.pubkey, max(q.asked) AS asked FROM request AS q
                  WHERE q.kind = 62 AND q.tag[1] = 'relay' AND q.tag[2] = 'ALL_RELAYS' GROUP BY ALL)
SELECT e.* EXCLUDE (path) REPLACE (
         coalesce(w.insert_day, e.insert_day) AS insert_day,
         e.deletion_requested OR e.kind NOT IN (5, 62) AND d.target IS NOT NULL OR coalesce(e.created_at <= u.asked, false)
           AS deletion_requested,
         e.expired OR coalesce(regexp_full_match(folder.tag(e.tags, 'expiration'), '0*[1-9][0-9]{0,18}')
                               AND TRY_CAST(folder.tag(e.tags, 'expiration') AS UBIGINT)
                                   < 86400 * ((SELECT c.as_of FROM folder.cut AS c) - DATE '1970-01-01' + 1), false) AS expired,
         e.vanish_requested OR coalesce(e.created_at <= v.asked, false) AS vanish_requested)
FROM folder.event_row AS e
LEFT JOIN twice AS w ON w.id = e.id
LEFT JOIN deleted AS d ON d.pubkey = e.pubkey AND d.target = e.id
LEFT JOIN deleted_up_to AS u ON u.pubkey = e.pubkey AND u.target = folder.coordinate(e.kind, e.pubkey, e.tags)
LEFT JOIN vanished AS v ON v.pubkey = e.pubkey
WHERE w.id IS NULL OR w.path = e.path;

-- One row per event id. content is NULL unless level = 'full'. Here and in bb.sighting each column names its table:
-- DuckDB 2.0.1 refuses a macro with a parameter id over a view that names a column id alone.
CREATE OR REPLACE VIEW bb.event AS
SELECT e.* EXCLUDE (path) FROM folder.event_row AS e WHERE folder.one()
UNION ALL
SELECT e.* FROM folder.event AS e WHERE NOT folder.one();

CREATE OR REPLACE VIEW folder.sighting_row AS
SELECT s.* FROM read_parquet(folder.files('sightings/**/*.parquet'), hive_partitioning = false) AS s;

-- The relay map can change between two cuts: the newest folder says the canonical relay of a URL.
CREATE OR REPLACE VIEW folder.sighting AS
SELECT s.* FROM folder.sighting_row AS s WHERE folder.one()
UNION ALL
SELECT s.* REPLACE (coalesce(r.relay, s.relay) AS relay)
FROM folder.sighting_row AS s LEFT JOIN folder.canonical AS r ON r.url = s.url WHERE NOT folder.one();

-- One row per event, canonical relay, method, access and import run.
CREATE OR REPLACE VIEW bb.sighting AS
SELECT s.id, s.created_at, any_value(s.kind) AS kind, s.relay, s.method, s.access, s.import_id,
       min(s.first_seen) AS first_seen, min(s.insert_day) AS insert_day
FROM folder.sighting AS s
GROUP BY s.id, s.created_at, s.relay, s.method, s.access, s.import_id;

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


-- The other statistics and the current state, computed from the events and the sightings of the folders up to the cut:
-- with a filter, those of the filter.

-- The day and the month of a created_at, UTC in any time zone of the session. 2106-02-07 holds every later second.
CREATE OR REPLACE MACRO folder.day(t) AS DATE '1970-01-01' + CAST(least(t, 4294967295) // 86400 AS INTEGER);
CREATE OR REPLACE MACRO folder.month(t) AS CAST(date_trunc('month', folder.day(t)) AS DATE);

-- One row per event and canonical relay: the first insert day, and the first time of that day, from any run and from
-- this installation. The name that stands for the relays of an import is no relay.
CREATE OR REPLACE VIEW folder.pair AS
SELECT id, created_at, any_value(kind) AS kind, relay, min(insert_day) AS insert_day,
       arg_min(first_seen, (insert_day, first_seen)) AS first_seen,
       arg_min(first_seen, (insert_day, first_seen)) FILTER (import_id IS NULL) AS first_local
FROM folder.sighting
WHERE relay NOT IN (SELECT url FROM bb.relay WHERE network = 'import')
GROUP BY id, created_at, relay;

CREATE OR REPLACE VIEW bb.relay_span AS
SELECT relay, min(created_at) AS first_created_at, max(created_at) AS last_created_at, min(first_local) AS first_seen,
       max(first_local) AS last_seen, (SELECT as_of FROM folder.cut) AS as_of
FROM folder.pair GROUP BY relay;

CREATE OR REPLACE VIEW bb.author_kind AS
SELECT pubkey, kind, CAST(count(*) AS UBIGINT) AS events, min(created_at) AS first_created_at,
       max(created_at) AS last_created_at, min(insert_day) AS first_insert_day, (SELECT as_of FROM folder.cut) AS as_of
FROM bb.event GROUP BY pubkey, kind;

-- A key whose every event is of a kind that one-time keys sign is no author. The first week starts on 1970-01-01.
CREATE OR REPLACE VIEW bb.author_day AS
SELECT DISTINCT folder.day(created_at) AS day, pubkey[1:16] AS pubkey_prefix, (SELECT as_of FROM folder.cut) AS as_of
FROM bb.event WHERE kind NOT IN (445, 1059);

CREATE OR REPLACE VIEW bb.active_authors AS
SELECT p.period, greatest(CAST(date_trunc(p.period, a.day) AS DATE), DATE '1970-01-01') AS start,
       CAST(count(DISTINCT a.pubkey) AS UBIGINT) AS authors, (SELECT as_of FROM folder.cut) AS as_of
FROM (SELECT DISTINCT folder.day(created_at) AS day, pubkey FROM bb.event WHERE kind NOT IN (445, 1059)) AS a
CROSS JOIN (VALUES ('day'), ('week'), ('month')) AS p(period)
GROUP BY ALL;

CREATE OR REPLACE VIEW bb.author_relay AS
SELECT e.pubkey[1:16] AS pubkey_prefix, p.relay, CAST(count(*) AS UBIGINT) AS events,
       min(p.insert_day) AS first_insert_day, (SELECT as_of FROM folder.cut) AS as_of
FROM folder.pair AS p JOIN bb.event AS e ON e.id = p.id AND e.created_at = p.created_at
WHERE e.kind NOT IN (445, 1059) GROUP BY ALL;

-- The months that ended by the cut, as the instance counts them, among the 1,000 relays with the most events of each.
-- The time before 2020 is one month, 1970-01-01, and that from 2040 has no end. A folder does not say how much of a month
-- the sessions had to cover, so the covered shares are not known here.
CREATE OR REPLACE VIEW bb.overlap AS
WITH held AS (SELECT CASE WHEN p.created_at < 1577836800 THEN DATE '1970-01-01'
                          ELSE folder.month(p.created_at) END AS month, p.id, p.relay, r.relay_id
              FROM folder.pair AS p JOIN bb.relay AS r ON r.url = p.relay WHERE p.created_at < 2208988800),
     ended AS (SELECT * FROM held WHERE month + INTERVAL 1 MONTH <= (SELECT as_of FROM folder.cut)),
     relays AS (SELECT month, relay, count(*) AS events FROM ended GROUP BY month, relay, relay_id
                QUALIFY row_number() OVER (PARTITION BY month ORDER BY count(*) DESC, relay_id) <= 1000),
     top AS (SELECT e.month, e.id, e.relay FROM ended AS e SEMI JOIN relays AS r ON r.month = e.month AND r.relay = e.relay),
     pairs AS (SELECT a.month, a.relay AS relay_a, b.relay AS relay_b, count(*) AS shared
               FROM top AS a JOIN top AS b ON b.month = a.month AND b.id = a.id AND b.relay <> a.relay GROUP BY ALL)
SELECT p.month, p.relay_a, p.relay_b, CAST(p.shared AS UBIGINT) AS shared, CAST(a.events AS UBIGINT) AS events_a,
       CAST(b.events AS UBIGINT) AS events_b, p.shared / (a.events + b.events - p.shared) AS jaccard,
       p.shared / a.events AS a_in_b, p.shared / b.events AS b_in_a, CAST(NULL AS DOUBLE) AS covered_share_a,
       CAST(NULL AS DOUBLE) AS covered_share_b, (SELECT as_of FROM folder.cut) AS as_of
FROM pairs AS p
JOIN relays AS a ON a.month = p.month AND a.relay = p.relay_a
JOIN relays AS b ON b.month = p.month AND b.relay = p.relay_b;

-- The newest created_at wins, then the lowest id. A version dated over a day after its arrival does not compete: the
-- arrival is the first time on a relay up to its insert day, or the end of that day with none.
CREATE OR REPLACE VIEW bb.current AS
WITH version AS (SELECT kind, pubkey, created_at, id, insert_day,
                        CASE WHEN kind >= 30000 THEN coalesce(folder.tag(tags, 'd'), '') ELSE '' END AS d
                 FROM bb.event
                 WHERE kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999),
     arrival AS (SELECT v.id, min(p.first_seen) AS at
                 FROM version AS v
                 JOIN folder.pair AS p ON p.id = v.id AND p.created_at = v.created_at AND p.insert_day <= v.insert_day
                 GROUP BY v.id)
SELECT v.kind, v.pubkey, v.d, v.created_at, v.id,
       CAST(count(*) OVER (PARTITION BY v.kind, v.pubkey, v.d) AS UBIGINT) AS versions,
       (SELECT as_of FROM folder.cut) AS as_of
FROM version AS v LEFT JOIN arrival AS a ON a.id = v.id
WHERE v.created_at <= 86400 + coalesce(epoch_ms(a.at) // 1000, (v.insert_day - DATE '1970-01-01' + 1) * 86400)
QUALIFY row_number() OVER (PARTITION BY v.kind, v.pubkey, v.d ORDER BY v.created_at DESC, v.id) = 1;

CREATE OR REPLACE MACRO folder.current_rows(of) AS TABLE
SELECT e.pubkey, e.created_at, e.id, e.deletion_requested, e.content, e.tags
FROM bb.event AS e WHERE e.kind = of AND e.id IN (SELECT c.id FROM bb.current AS c WHERE c.kind = of);

CREATE OR REPLACE VIEW bb.current_profile AS SELECT * FROM folder.current_rows(0);
CREATE OR REPLACE VIEW bb.current_follows AS SELECT * FROM folder.current_rows(3);
CREATE OR REPLACE VIEW bb.current_relay_list AS SELECT * FROM folder.current_rows(10002);

-- The valid p tags of each current kind 3, no self-follow.
CREATE OR REPLACE VIEW bb.follows AS
SELECT DISTINCT t[2] AS followed, pubkey AS follower, (SELECT as_of FROM folder.cut) AS as_of
FROM (SELECT pubkey, unnest(tags) AS t FROM bb.current_follows)
WHERE t[1] = 'p' AND regexp_full_match(t[2], '[0-9a-f]{64}') AND t[2] <> repeat('0', 64) AND t[2] <> pubkey;
