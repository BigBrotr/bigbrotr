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
         e.deletion_requested OR e.kind <> 5 AND d.target IS NOT NULL OR coalesce(e.created_at <= u.asked, false)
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

-- One row per event id. content is NULL unless level = 'full'. Here and in bb.copy_changes each column names its table:
-- DuckDB 2.0.1 refuses a macro with a parameter id over a view that names a column id alone.
CREATE OR REPLACE VIEW bb.events AS
SELECT e.* EXCLUDE (path) FROM folder.event_row AS e WHERE folder.one()
UNION ALL
SELECT e.* FROM folder.event AS e WHERE NOT folder.one();

CREATE OR REPLACE VIEW folder.change_row AS
SELECT c.* FROM read_parquet(folder.files('copy_changes/**/*.parquet'), hive_partitioning = false) AS c;

-- The relay map can change between two cuts: the newest folder says the relay of a URL.
CREATE OR REPLACE VIEW folder.change AS
SELECT c.* FROM folder.change_row AS c WHERE folder.one()
UNION ALL
SELECT c.* REPLACE (coalesce(r.relay, c.relay) AS relay)
FROM folder.change_row AS c LEFT JOIN folder.canonical AS r ON r.url = c.url WHERE NOT folder.one();

-- One row for each time that a copy, one event at one URL of a relay, was found, not found any more, or found again, by
-- how that was noticed. A copy whose rows were removed and that was read again is in two folders: its first time counts.
CREATE OR REPLACE VIEW bb.copy_changes AS
SELECT c.id, c.created_at, any_value(c.kind) AS kind, c.relay, c.url, c.change_number,
       folder.state(c.change_number) AS state, c.method, c.with_auth, c.import_id,
       arg_min(c.noticed_at, (c.insert_day, c.noticed_at)) AS noticed_at, min(c.insert_day) AS insert_day
FROM folder.change AS c
GROUP BY c.id, c.created_at, c.relay, c.url, c.change_number, c.method, c.with_auth, c.import_id;

