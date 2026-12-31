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
