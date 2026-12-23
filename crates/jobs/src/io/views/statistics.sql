
-- The statistics and the current state, computed from the events and the sightings of this folder up to its cut: with a
-- filter, those of the filter. The schema folder holds what these views share.
CREATE SCHEMA IF NOT EXISTS folder;

CREATE OR REPLACE VIEW folder.cut AS
SELECT cut.as_of AS as_of FROM read_json('MANIFEST.json', columns = {cut: 'STRUCT(as_of DATE)'});

-- The day and the month of a created_at, UTC in any time zone of the session. 2106-02-07 holds every later second.
CREATE OR REPLACE MACRO folder.day(t) AS DATE '1970-01-01' + CAST(least(t, 4294967295) // 86400 AS INTEGER);
CREATE OR REPLACE MACRO folder.month(t) AS CAST(date_trunc('month', folder.day(t)) AS DATE);

-- One row per event and canonical relay: the first insert day, and the first time of that day, from any run and from
-- this installation. The name that stands for the relays of an import is no relay.
CREATE OR REPLACE VIEW folder.pair AS
SELECT id, created_at, any_value(kind) AS kind, relay, min(insert_day) AS insert_day,
       arg_min(first_seen, (insert_day, first_seen)) AS first_seen,
       arg_min(first_seen, (insert_day, first_seen)) FILTER (import_id IS NULL) AS first_local
FROM read_parquet('sightings/**/*.parquet', hive_partitioning = false)
WHERE relay NOT IN (SELECT url FROM bb.relay WHERE network = 'import')
GROUP BY id, created_at, relay;

-- The kind registry of the build that wrote this folder, one row per kind or closed range of kinds.
CREATE OR REPLACE VIEW folder.kinds AS
SELECT * FROM (VALUES
{kinds}
) AS k(first, last, name, nip, family);

-- The row of one kind comes before the range that holds it.
CREATE OR REPLACE VIEW bb.kind_day AS
WITH counted AS (SELECT folder.day(created_at) AS day, kind, CAST(count(*) AS UBIGINT) AS events,
                        CAST(sum(content_bytes) AS UBIGINT) AS content_bytes FROM bb.event GROUP BY ALL),
     named AS (SELECT c.kind, k.name, k.nip, k.family FROM (SELECT DISTINCT kind FROM counted) AS c
               JOIN folder.kinds AS k ON c.kind BETWEEN k.first AND k.last
               QUALIFY row_number() OVER (PARTITION BY c.kind ORDER BY k.last - k.first) = 1)
SELECT c.day, c.kind, n.name, n.nip, coalesce(n.family, 'other') AS family, c.events, c.content_bytes,
       (SELECT as_of FROM folder.cut) AS as_of
FROM counted AS c LEFT JOIN named AS n ON n.kind = c.kind;

CREATE OR REPLACE VIEW bb.relay_day AS
SELECT relay, folder.day(created_at) AS day, CAST(count(*) AS UBIGINT) AS events,
       (SELECT as_of FROM folder.cut) AS as_of
FROM folder.pair GROUP BY ALL;

CREATE OR REPLACE VIEW bb.relay_kind_month AS
SELECT relay, folder.month(created_at) AS month, kind, CAST(count(*) AS UBIGINT) AS events,
       (SELECT as_of FROM folder.cut) AS as_of
FROM folder.pair GROUP BY ALL;

CREATE OR REPLACE VIEW bb.relay_span AS
SELECT relay, min(created_at) AS first_created_at, max(created_at) AS last_created_at, min(first_local) AS first_seen,
       max(first_local) AS last_seen, (SELECT as_of FROM folder.cut) AS as_of
FROM folder.pair GROUP BY relay;

CREATE OR REPLACE VIEW bb.author_kind AS
SELECT pubkey, kind, CAST(count(*) AS UBIGINT) AS events, min(created_at) AS first_created_at,
       max(created_at) AS last_created_at, min(insert_day) AS first_insert_day, (SELECT as_of FROM folder.cut) AS as_of
FROM bb.event GROUP BY pubkey, kind;

-- A key whose every event is a gift wrap (kind 1059) is no author. The first week starts on 1970-01-01.
CREATE OR REPLACE VIEW bb.author_day AS
SELECT DISTINCT folder.day(created_at) AS day, pubkey[1:16] AS pubkey_prefix, (SELECT as_of FROM folder.cut) AS as_of
FROM bb.event WHERE kind <> 1059;

CREATE OR REPLACE VIEW bb.active_authors AS
SELECT p.period, greatest(CAST(date_trunc(p.period, a.day) AS DATE), DATE '1970-01-01') AS start,
       CAST(count(DISTINCT a.pubkey) AS UBIGINT) AS authors, (SELECT as_of FROM folder.cut) AS as_of
FROM (SELECT DISTINCT folder.day(created_at) AS day, pubkey FROM bb.event WHERE kind <> 1059) AS a
CROSS JOIN (VALUES ('day'), ('week'), ('month')) AS p(period)
GROUP BY ALL;

CREATE OR REPLACE VIEW bb.author_relay AS
SELECT e.pubkey[1:16] AS pubkey_prefix, p.relay, CAST(count(*) AS UBIGINT) AS events,
       min(p.insert_day) AS first_insert_day, (SELECT as_of FROM folder.cut) AS as_of
FROM folder.pair AS p JOIN bb.event AS e ON e.id = p.id AND e.created_at = p.created_at
WHERE e.kind <> 1059 GROUP BY ALL;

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
                        CASE WHEN kind >= 30000 THEN coalesce(list_filter(tags, lambda t: t[1] = 'd')[1][2], '')
                             ELSE '' END AS d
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
