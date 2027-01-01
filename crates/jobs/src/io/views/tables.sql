-- One row per reading of a relay: what was asked, how far it got, and why it ended. One that went on in a later folder has
-- a row in each: the last one counts.
CREATE OR REPLACE VIEW bb.readings AS
SELECT r.* FROM read_parquet(folder.files('readings/*.parquet')) AS r
QUALIFY row_number() OVER (PARTITION BY r.relay_url_id, r.started_at, r.looks_at ORDER BY r.ended_at DESC) = 1;

-- The latest check of each type per relay up to the cut, the checks of its host included. A nip11 or an ssl that
-- the installation held back leaves the one before it, as in relay_latest of the instance.
CREATE OR REPLACE VIEW bb.relay_checks_latest AS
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
               FROM checks AS c LEFT JOIN bb.relay_urls AS r ON r.url = c.url
               WHERE c.relay IS NOT NULL),
     of_relay AS (SELECT * EXCLUDE (host, url, port) FROM checks WHERE relay IS NOT NULL
                  UNION ALL
                  SELECT h.relay, c.* EXCLUDE (host, url, port, relay)
                  FROM checks AS c JOIN hosts AS h ON h.host = c.host
                  WHERE c.relay IS NULL AND (c.type <> 'ssl' OR c.port IS NOT DISTINCT FROM h.tls_port)),
     latest AS (SELECT * FROM of_relay
                QUALIFY row_number() OVER (PARTITION BY relay, type ORDER BY checked_at DESC, status) = 1)
SELECT c.relay, c.type, c.checked_at, c.status, c.reason, c.ms, r.health
FROM latest AS c LEFT JOIN bb.relay_urls AS r ON r.url = c.relay;

-- The lookup views, each a macro with the parameters of the view: FROM bb.event_by_id(id := '...'). They read every
-- file of the table: a folder has no index.
CREATE OR REPLACE MACRO bb.event_by_id(id) AS TABLE
SELECT e.* FROM bb.events AS e WHERE e.id = lower(id);

CREATE OR REPLACE MACRO bb.copy_changes_of(id) AS TABLE
SELECT c.id, c.relay, c.url, c.change_number, c.state, c.method, c.with_login, c.import_id, c.noticed_at,
       -- a created_at from year 10000 on has no delay that fits: NULL
       CASE WHEN c.method = 'live' AND c.change_number = 0 AND c.created_at < 253402300800
            THEN epoch_ms(c.noticed_at) - CAST(c.created_at AS BIGINT) * 1000 END AS delay_ms
FROM bb.copy_changes AS c WHERE c.id = lower(id);

CREATE OR REPLACE MACRO bb.events_of(author, kinds) AS TABLE
SELECT e.* FROM bb.events AS e
WHERE e.pubkey = lower(author) AND (len(kinds) = 0 OR list_contains(kinds, e.kind))
ORDER BY e.created_at DESC, e.id;

CREATE OR REPLACE MACRO bb.feed(kind) AS TABLE
SELECT e.* FROM (
  -- a page that ends inside a second holds the highest ids of it, as on the instance
  SELECT p.* FROM bb.events AS p WHERE p.kind = kind ORDER BY p.created_at DESC, p.id DESC LIMIT 100) AS e
ORDER BY e.created_at DESC, e.id;

-- The tags that NIP-01 indexes: a name of one letter, with a value.
CREATE OR REPLACE MACRO bb.tagged(name, value) AS TABLE
SELECT e.id, e.kind, e.pubkey, e.created_at FROM bb.events AS e
WHERE regexp_full_match(name, '[A-Za-z]') AND len(list_filter(e.tags, lambda t: t[1] = name AND t[2] = value)) > 0;
