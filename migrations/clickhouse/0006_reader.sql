-- online
-- The read-only SQL surface of v0.3: the database bb, the user reader with its profile bb_reader, the CPU workloads,
-- and the base and lookup views (docs/spec/api.md#sql-limits, docs/spec/data.md#views, docs/spec/data.md#presence).
-- A table name has no database: migrate puts the database of its engine URL in place of every bigbrotr., and the
-- views go to bb, which in a test database D is D itself with the prefix bb_ (D.bb_event), so that the drop of D
-- removes them and their grants. {password:String} is the password of the engine URL; the user step of migrate then
-- sets the one of the secret file ch_reader. {reads_threads:UInt64} is half the cores of the ClickHouse host: migrate
-- writes it into the text, because the engine takes no query parameter in a SETTINGS clause.
-- Users, resources and workloads are global and every test database migrates at once, so each is created only when
-- missing and never altered here (docs/spec/code.md#isolation). There are two exceptions, each the same in every run
-- on one engine: the profile is set to the values below, so an engine with an older bb_reader takes these limits, and
-- the password of reader is set to the one of the engine URL, so a reader that this file did not create keeps no
-- other password. Each statement is safe to run again.

CREATE DATABASE IF NOT EXISTS bb;

-- The CPU share of every read: reads take at most half the cores; inside the reads the operator comes first.
-- A query with no workload (the writers at v0.3) is not scheduled, so a read never waits for it to end.
CREATE RESOURCE IF NOT EXISTS cpu (MASTER THREAD, WORKER THREAD);
CREATE WORKLOAD IF NOT EXISTS all;
CREATE WORKLOAD IF NOT EXISTS writes IN all SETTINGS priority = 0;
CREATE WORKLOAD IF NOT EXISTS reads IN all SETTINGS priority = 1, max_concurrent_threads = {reads_threads:UInt64};
CREATE WORKLOAD IF NOT EXISTS reads_operator IN reads SETTINGS priority = 0;

-- readonly = 2 lets a query set every setting that has no constraint: each setting that would pass a limit is CONST
-- (docs/spec/api.md#sql-limits). The profile has no settings before the ALTER, and reader is created after it.
CREATE SETTINGS PROFILE IF NOT EXISTS bb_reader;
ALTER SETTINGS PROFILE bb_reader SETTINGS
    readonly = 2,                              -- SELECT; SET only inside these constraints
    max_execution_time = 600 MIN 1 MAX 3600,   -- a session may raise it, up to one hour; 0 (no limit) is refused
    max_memory_usage = 4000000000 CONST,
    max_threads = 4 CONST,
    max_concurrent_queries_for_user = 16 CONST,  -- the operator's slots (start value)
    use_concurrency_control = 1 CONST,         -- 0 takes the query out of the CPU workload
    max_result_bytes = 1000000000 CONST,
    workload = 'reads_operator' CONST;

CREATE USER IF NOT EXISTS reader IDENTIFIED WITH sha256_password BY {password:String} SETTINGS PROFILE bb_reader;
-- The CREATE leaves a reader that is already there as it is, with any password and any number of them. This sets the
-- one password and nothing else: a statement that names SETTINGS here would replace the profile list of reader, and
-- with it every profile that a later file adds to the list.
ALTER USER reader IDENTIFIED WITH sha256_password BY {password:String};

-- The raw tables, the views, and the relay map that every view applies (docs/spec/data.md#canonical). Never *.*.
GRANT SELECT ON bigbrotr.* TO reader;
GRANT SELECT ON bb.* TO reader;
GRANT dictGet ON bigbrotr.canon TO reader;

-- Scan views. Each merges with FINAL per partition, so its memory is bounded by the largest month
-- (docs/spec/data.md#exact-counts). A filter on a hex column reads every row the view covers: give a kind and a
-- created_at range, or use a lookup view.

CREATE OR REPLACE VIEW bb.event (
  id          String                                       COMMENT 'Event id, lower-case hex.',
  pubkey      String                                       COMMENT 'Public key of the author, lower-case hex.',
  kind        UInt16                                       COMMENT 'Event kind.',
  created_at  UInt64                                       COMMENT 'The time the author wrote, Unix seconds, as signed: any value up to 2^64 - 1.',
  tags        Array(Array(String))                         COMMENT 'The tags; [] at level meta.',
  content     Nullable(String)                             COMMENT 'The content; NULL unless level = full.',
  sig         Nullable(String)                             COMMENT 'Signature, lower-case hex; NULL at level meta.',
  level       Enum8('meta' = 10, 'lean' = 20, 'full' = 30) COMMENT 'Storage level: full keeps everything, lean drops content, meta also drops tags and sig.',
  content_len UInt32                                       COMMENT 'Bytes of content as received, at every level.',
  ins         UInt16                                       COMMENT 'Insert day of the first body row of this id at its level: days since 1970-01-01, UTC.'
) AS
SELECT lower(hex(id)) AS id, lower(hex(pubkey)) AS pubkey, kind, created_at, tags,
       if(level = 'full', content, NULL) AS content, if(level = 'meta', NULL, lower(hex(sig))) AS sig, level,
       content_len, ins
FROM bigbrotr.events FINAL
SETTINGS do_not_merge_across_partitions_select_final = 1
COMMENT 'One row per event id. Slow: give a kind and a created_at range; one id is bb.event_by_id. content is NULL unless level = full. Exact: rows merged with FINAL, per month.';

CREATE OR REPLACE VIEW bb.sighting (
  id         String        COMMENT 'Event id, lower-case hex.',
  created_at UInt64        COMMENT 'created_at of the event.',
  kind       UInt16        COMMENT 'Kind of the event.',
  relay_url  String        COMMENT 'The canonical relay: the address, or the relay it is an alias of (relay map).',
  method     String        COMMENT 'How the copy came: live, req, neg (announced by NIP-77, not served) or import.',
  access     String        COMMENT 'anon, or auth when the relay asked for NIP-42 AUTH.',
  src        UInt16        COMMENT '0: this installation; N: the import run N.',
  first_seen DateTime64(3) COMMENT 'First arrival over the addresses of the relay, UTC milliseconds; live: local receive time.',
  ins        UInt16        COMMENT 'First insert day of the row: days since 1970-01-01, UTC.'
) AS
SELECT lower(hex(s.id)) AS id, s.created_at AS created_at, CAST(any(s.kind) AS UInt16) AS kind, r.url AS relay_url,
       replaceOne(toString(s.method), '_auth', '') AS method,
       if(endsWith(toString(s.method), '_auth'), 'auth', 'anon') AS access,
       s.src AS src, CAST(min(s.first_seen) AS DateTime64(3)) AS first_seen, CAST(min(s.ins) AS UInt16) AS ins
FROM bigbrotr.sightings AS s
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r
        ON r.id = dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(s.relay), s.relay)
GROUP BY s.created_at, s.id, relay_url, method, access, src
SETTINGS optimize_aggregation_in_order = 1
COMMENT 'One row per event, canonical relay, method, access and source. Slow: give a kind and a created_at range; one id is bb.sightings_of. Exact: grouped by the key.';

CREATE OR REPLACE VIEW bb.relay (
  relay_id          UInt32                   COMMENT 'Registry id of the address.',
  url               String                   COMMENT 'The address: canonical URL with its path.',
  canonical_url     String                   COMMENT 'The relay the address counts as in every other view (relay map): url itself unless an alias.',
  network           Enum8('clearnet' = 1, 'tor' = 2, 'i2p' = 3, 'loki' = 4, 'import' = 5) COMMENT 'Network of the address; import for the pseudo relay of an import.',
  state             Enum8('' = 0, 'active' = 1, 'dormant' = 2, 'alias' = 3, 'blocked' = 4) COMMENT 'State from the latest relay_state_log row; empty when the address has none.',
  state_reason      String                   COMMENT 'Reason of the latest row that changed the state, such as down-7d or refused-30d for a dormant relay.',
  health            Enum8('' = 0, 'up' = 1, 'flaky' = 2, 'down' = 3, 'unknown' = 4) COMMENT 'Health from the latest relay_state_log row.',
  round_outcome     Enum8('' = 0, 'answered' = 1, 'limited' = 2, 'failed' = 3, 'refused' = 4, 'unknown' = 5) COMMENT 'Outcome of the latest census round that changed it; empty when no round wrote a row.',
  alias_of_url      Nullable(String)         COMMENT 'The canonical relay of the target when state = alias, else NULL.',
  discovered_at     DateTime64(3)            COMMENT 'When the address entered the registry, UTC milliseconds.',
  discovered_source String                   COMMENT 'Where the address was found first.'
) AS
SELECT r.id AS relay_id, r.url AS url, c.url AS canonical_url, r.network AS network, l.state AS state,
       toString(l.state_reason) AS state_reason, l.health AS health, l.round_outcome AS round_outcome,
       if(l.state = 'alias', a.url, NULL) AS alias_of_url, r.discovered_at AS discovered_at,
       toString(r.discovered_source) AS discovered_source
FROM bigbrotr.relays AS r FINAL
LEFT JOIN (SELECT relay, argMax(to_state, at) AS state, argMaxIf(reason, at, from_state != to_state) AS state_reason,
                  argMax(health, at) AS health, argMax(round_outcome, at) AS round_outcome,
                  argMax(alias_of, at) AS alias_of
           FROM bigbrotr.relay_state_log GROUP BY relay) AS l ON l.relay = r.id
LEFT JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS c
       ON c.id = dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(r.id), r.id)
LEFT JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS a
       ON a.id = dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(l.alias_of), l.alias_of)
SETTINGS join_use_nulls = 0
COMMENT 'One row per relay address, with its latest state. url is the address; canonical_url applies the relay map.';

CREATE OR REPLACE VIEW bb.session (
  id            UInt64                          COMMENT 'Session id, never reused.',
  relay_url     String                          COMMENT 'The address that was asked (no relay map: the address is the fact).',
  relay         UInt32                          COMMENT 'Registry id of the address.',
  access        Enum8('anon' = 1, 'auth' = 2)   COMMENT 'anon, or auth after NIP-42 AUTH.',
  method        Enum8('live' = 1, 'req' = 2, 'neg' = 3) COMMENT 'live (arrival window), req (REQ walk) or neg (NIP-77).',
  filter        String                          COMMENT 'The filter as JSON: since and until (the asked window), skipped or kept kinds, saturated seconds.',
  t_from        UInt64                          COMMENT 'req, neg: start of the created_at window covered, included.',
  t_to          UInt64                          COMMENT 'req, neg: end of the created_at window covered, excluded; t_from = t_to covers nothing.',
  started       DateTime64(3)                   COMMENT 'When the session started; live: start of the arrival window covered.',
  ended         DateTime64(3)                   COMMENT 'When the session ended; 1970-01-01 while open.',
  found         UInt64                          COMMENT 'Copies or ids found.',
  missing       UInt64                          COMMENT 'Ids announced and never served.',
  remote_ids    UInt64                          COMMENT 'neg: size of the set of the relay for the window; 0 for req and live.',
  bytes         UInt64                          COMMENT 'Bytes received in the session.',
  messages      UInt64                          COMMENT 'Relay messages received.',
  pages         UInt32                          COMMENT 'REQ pages or NEG-MSG rounds.',
  rejected      Map(String, UInt32)             COMMENT 'Copies not stored, by reason.',
  unserved      Array(String)                   COMMENT 'Up to 100 ids announced and never served, lower-case hex.',
  tls           Enum8('none' = 0, 'verified' = 1) COMMENT 'ws, or wss with a valid chain.',
  status        Enum8('open' = 0, 'ok' = 1, 'interrupted' = 2, 'saturated' = 3, 'refused_auth' = 4,
                      'refused_size' = 5, 'refused_age' = 6, 'refused' = 7, 'violation' = 8,
                      'budget' = 9, 'inconsistent' = 10) COMMENT 'How the session ended (docs/spec/data.md#sessions).',
  missing_known UInt64                          COMMENT 'req: known ids of the walked stretches that the walk did not return.'
) AS
SELECT s.id AS id, r.url AS relay_url, s.relay AS relay, s.access AS access, s.method AS method, s.filter AS filter,
       s.t_from AS t_from, s.t_to AS t_to, s.started AS started, s.ended AS ended, s.found AS found,
       s.missing AS missing, s.remote_ids AS remote_ids, s.bytes AS bytes, s.messages AS messages, s.pages AS pages,
       CAST(s.rejected, 'Map(String, UInt32)') AS rejected, arrayMap(x -> lower(hex(x)), s.unserved) AS unserved,
       s.tls AS tls, s.status AS status, s.missing_known AS missing_known
FROM bigbrotr.sessions AS s FINAL
LEFT JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = s.relay
SETTINGS do_not_merge_across_partitions_select_final = 1, join_use_nulls = 0
COMMENT 'One row per session, the proof of coverage: what was asked of which address, over which window, and how it ended. Exact: rows merged with FINAL.';

CREATE OR REPLACE VIEW bb.sample (
  id         String        COMMENT 'The event id asked, lower-case hex.',
  created_at UInt64        COMMENT 'created_at of the event.',
  kind       UInt16        COMMENT 'Kind of the event.',
  relay_url  String        COMMENT 'The canonical relay of the address asked (relay map).',
  session    UInt64        COMMENT 'The session that sampled the id (bb.session).',
  claim      Enum8('known' = 1, 'announced' = 2, 'elsewhere' = 3, 'deleted_target' = 4) COMMENT 'Why the id was asked.',
  outcome    Enum8('served' = 1, 'not_served' = 2, 'not_checkable' = 3) COMMENT 'What the relay did with the request.',
  asked_at   DateTime64(3) COMMENT 'The last request for the id, UTC milliseconds.',
  ins        UInt16        COMMENT 'Insert day of the epoch that wrote the row.'
) AS
SELECT lower(hex(s.id)) AS id, s.created_at AS created_at, s.kind AS kind, r.url AS relay_url, s.session AS session,
       s.claim AS claim, s.outcome AS outcome, s.asked_at AS asked_at, s.ins AS ins
FROM bigbrotr.samples AS s FINAL
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r
        ON r.id = dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(s.relay), s.relay)
SETTINGS do_not_merge_across_partitions_select_final = 1
COMMENT 'One row per id that a spot check asked a relay again, with the claim and the outcome. Exact: rows merged with FINAL, per month.';

CREATE OR REPLACE VIEW bb.relay_check_latest (
  relay_url String        COMMENT 'The canonical relay (relay map).',
  type      Enum8('open' = 1, 'read' = 2, 'write' = 3, 'nip11' = 4, 'http' = 5, 'dns' = 6, 'ssl' = 7, 'net' = 8,
                  'geo' = 9, 'stored' = 10, 'retained' = 11) COMMENT 'The check; dns, ssl, net and geo are checks of the host of the relay.',
  at        DateTime64(3) COMMENT 'Start of the latest check of this type, UTC milliseconds.',
  status    Enum8('ok' = 1, 'fail' = 2, 'skip' = 3, 'unknown' = 4) COMMENT 'Result of the check.',
  reason    String        COMMENT 'Why it failed or was skipped, from a closed list; empty when ok.',
  ms        Nullable(UInt32) COMMENT 'Time of the check in milliseconds; NULL when not measured.',
  health    Enum8('' = 0, 'up' = 1, 'flaky' = 2, 'down' = 3, 'unknown' = 4) COMMENT 'Health of the relay after its latest check.'
) AS
-- the latest row as one tuple: argMax of a Nullable column alone would skip a NULL ms
SELECT r.url AS relay_url, l.type AS type, max(l.at) AS at,
       argMax(tuple(l.status, toString(l.reason), l.ms), l.at) AS latest,
       latest.1 AS status, latest.2 AS reason, latest.3 AS ms, any(h.health) AS health
FROM (SELECT relay, type, at, status, reason, ms FROM bigbrotr.relay_latest FINAL WHERE relay != 0
      UNION ALL
      SELECT x.id AS relay, l.type, l.at, l.status, l.reason, l.ms
      FROM bigbrotr.relay_latest AS l FINAL
      INNER JOIN (SELECT id, any(host) AS host FROM bigbrotr.relays GROUP BY id) AS x ON x.host = l.host
      WHERE l.relay = 0) AS l
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r
        ON r.id = dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(l.relay), l.relay)
LEFT JOIN (SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) AS c,
                  argMax(health, at) AS health
           FROM bigbrotr.relay_latest FINAL WHERE relay != 0 GROUP BY c) AS h
       ON h.c = r.id
GROUP BY relay_url, type
SETTINGS join_use_nulls = 0
COMMENT 'The latest check of each type per canonical relay, the checks of its host included. The rows of one relay and day: bigbrotr.checks.';

CREATE OR REPLACE VIEW bb.derived_state (
  tbl           String        COMMENT 'The derived table.',
  done_ins      UInt16        COMMENT 'The last insert day the table holds: days since 1970-01-01, UTC.',
  epoch         UInt32        COMMENT 'Build epoch; a rebuild starts a new one.',
  canon         UInt32        COMMENT 'Relay map version the table was built with.',
  canon_removed UInt32        COMMENT 'Oldest relay map version of the rows kept for removed months; 0: none.',
  kept_months   Array(UInt32) COMMENT 'Months (YYYYMM) kept because their source was removed.',
  state         Enum8('ok' = 1, 'rebuilding' = 2, 'failed' = 3) COMMENT 'ok, rebuilding or failed.',
  updated       DateTime64(3) COMMENT 'When the row was written, UTC milliseconds.'
) AS
SELECT toString(tbl) AS tbl, done_ins, epoch, canon, canon_removed, kept_months, state, updated
FROM bigbrotr.derived_state FINAL
COMMENT 'Freshness of each derived table and the relay map version it was built with.';

-- Lookup views: parametric, each hits a key. The id, author and value parameters are hex.

CREATE OR REPLACE VIEW bb.event_by_id (
  id          String                                       COMMENT 'Event id, lower-case hex.',
  pubkey      String                                       COMMENT 'Public key of the author, lower-case hex.',
  kind        UInt16                                       COMMENT 'Event kind.',
  created_at  UInt64                                       COMMENT 'The time the author wrote, Unix seconds, as signed.',
  tags        Array(Array(String))                         COMMENT 'The tags; [] at level meta.',
  content     Nullable(String)                             COMMENT 'The content; NULL unless level = full.',
  sig         Nullable(String)                             COMMENT 'Signature, lower-case hex; NULL at level meta.',
  level       Enum8('meta' = 10, 'lean' = 20, 'full' = 30) COMMENT 'Storage level.',
  content_len UInt32                                       COMMENT 'Bytes of content as received, at every level.',
  ins         UInt16                                       COMMENT 'Insert day of the first body row of this id at its level.'
) AS
WITH
  -- the id_index rows of the 8-byte prefix: prefixes collide, so up to 8 events (a 64-bit multi-collision of 9 ids)
  (SELECT groupArray((kind, created_at, pk4)) FROM (
     SELECT DISTINCT kind, created_at, pk4 FROM bigbrotr.id_index WHERE id8 = substring(unhex({id:String}), 1, 8)
     LIMIT 8)) AS l
SELECT lower(hex(e.id)) AS id, lower(hex(e.pubkey)) AS pubkey, e.kind AS kind, e.created_at AS created_at,
       e.tags AS tags, if(e.level = 'full', e.content, NULL) AS content,
       if(e.level = 'meta', NULL, lower(hex(e.sig))) AS sig, e.level AS level, e.content_len AS content_len, e.ins AS ins
FROM bigbrotr.events AS e FINAL
-- the events key range of each row, as in bb.feed: kind and created_at from the tuple in has(l, ...), the pubkey
-- prefix from startsWith, one term per row
WHERE (startsWith(e.pubkey, l[1].3) OR startsWith(e.pubkey, l[2].3) OR startsWith(e.pubkey, l[3].3) OR startsWith(e.pubkey, l[4].3)
       OR startsWith(e.pubkey, l[5].3) OR startsWith(e.pubkey, l[6].3) OR startsWith(e.pubkey, l[7].3) OR startsWith(e.pubkey, l[8].3))
  AND has(l, (e.kind, e.created_at, substring(e.pubkey, 1, 4)))
  AND e.id = unhex({id:String})
SETTINGS do_not_merge_across_partitions_select_final = 1
COMMENT 'The event {id}, as bb.event: through id_index, then the events key. No row: not stored, or its insert day is not indexed yet.';

CREATE OR REPLACE VIEW bb.sightings_of (
  id         String           COMMENT 'Event id, lower-case hex.',
  relay_url  String           COMMENT 'The canonical relay (relay map).',
  method     String           COMMENT 'live, req, neg (announced, not served) or import.',
  access     String           COMMENT 'anon or auth.',
  src        UInt16           COMMENT '0: this installation; N: the import run N.',
  first_seen DateTime64(3)    COMMENT 'First arrival over the addresses of the relay, UTC milliseconds.',
  delay_ms   Nullable(Int64)  COMMENT 'first_seen - created_at in milliseconds, for local live sightings only; else NULL.'
) AS
WITH loc AS (SELECT created_at FROM bigbrotr.id_index
             WHERE id8 = substring(unhex({id:String}), 1, 8))   -- every id8 match: prefixes collide
SELECT lower({id:String}) AS id, r.url AS relay_url,
       replaceOne(toString(s.method), '_auth', '') AS method,
       if(endsWith(toString(s.method), '_auth'), 'auth', 'anon') AS access,
       s.src AS src, CAST(min(s.first_seen) AS DateTime64(3)) AS first_seen,
       -- a created_at from year 10000 on has no delay that fits: NULL
       if(method = 'live' AND src = 0 AND any(s.created_at) < 253402300800,
          toUnixTimestamp64Milli(min(s.first_seen)) - toInt64(any(s.created_at)) * 1000, NULL) AS delay_ms
FROM bigbrotr.sightings AS s
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r
        ON r.id = dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(s.relay), s.relay)
WHERE s.created_at IN (SELECT created_at FROM loc) AND s.id = unhex({id:String})
GROUP BY relay_url, method, access, src
COMMENT 'Which relays had event {id}, by method, access and source, first seen when. No row when provenance was off: config_log tells not recorded from no relay.';

CREATE OR REPLACE VIEW bb.events_of (
  id          String                                       COMMENT 'Event id, lower-case hex.',
  pubkey      String                                       COMMENT 'Public key of the author, lower-case hex.',
  kind        UInt16                                       COMMENT 'Event kind.',
  created_at  UInt64                                       COMMENT 'The time the author wrote, Unix seconds, as signed.',
  tags        Array(Array(String))                         COMMENT 'The tags; [] at level meta.',
  content     Nullable(String)                             COMMENT 'The content; NULL unless level = full.',
  sig         Nullable(String)                             COMMENT 'Signature, lower-case hex; NULL at level meta.',
  level       Enum8('meta' = 10, 'lean' = 20, 'full' = 30) COMMENT 'Storage level.',
  content_len UInt32                                       COMMENT 'Bytes of content as received, at every level.',
  ins         UInt16                                       COMMENT 'Insert day of the first body row of this id at its level.'
) AS
SELECT lower(hex(e.id)) AS id, lower(hex(e.pubkey)) AS pubkey, e.kind AS kind, e.created_at AS created_at,
       e.tags AS tags, if(e.level = 'full', e.content, NULL) AS content,
       if(e.level = 'meta', NULL, lower(hex(e.sig))) AS sig, e.level AS level, e.content_len AS content_len, e.ins AS ins
FROM bigbrotr.events AS e FINAL
WHERE e.pubkey = unhex({author:String})
  AND (has({kinds:Array(UInt16)}, e.kind)                     -- the events key, per kind
       OR (empty({kinds:Array(UInt16)})                       -- every kind: through by_author
           AND (e.kind, e.created_at) IN (SELECT kind, created_at FROM bigbrotr.by_author
                                          WHERE pk8 = substring(unhex({author:String}), 1, 8))))
ORDER BY created_at DESC, id
SETTINGS do_not_merge_across_partitions_select_final = 1
COMMENT 'The events of {author} of the kinds {kinds}, newest first, as bb.event; kinds = [] gives every kind, through by_author.';

CREATE OR REPLACE VIEW bb.feed (
  id          String                                       COMMENT 'Event id, lower-case hex.',
  pubkey      String                                       COMMENT 'Public key of the author, lower-case hex.',
  kind        UInt16                                       COMMENT 'Event kind.',
  created_at  UInt64                                       COMMENT 'The time the author wrote, Unix seconds, as signed.',
  tags        Array(Array(String))                         COMMENT 'The tags; [] at level meta.',
  content     Nullable(String)                             COMMENT 'The content; NULL unless level = full.',
  sig         Nullable(String)                             COMMENT 'Signature, lower-case hex; NULL at level meta.',
  level       Enum8('meta' = 10, 'lean' = 20, 'full' = 30) COMMENT 'Storage level.',
  content_len UInt32                                       COMMENT 'Bytes of content as received, at every level.',
  ins         UInt16                                       COMMENT 'Insert day of the first body row of this id at its level.'
) AS
WITH
  -- The newest 100 locator rows of the kind. Unmerged parts hold a row any number of times (a replayed epoch, a level
  -- raise and a rebuilt day each write it again), and it counts once: the read goes in key order from the end of each
  -- part, the copies of a row meet in the merge of the parts, and the read stops at row 100. So it reads the copies of
  -- those 100 rows and about 2 granules of each part, never the kind. The first two settings do that: with no LIMIT at
  -- the read (DISTINCT stops it), the engine buffers each part before the merge (2.1 M rows read of 3 M) and reads
  -- blocks of 65,409 rows (162,000 of 1.2 M). The other three are the defaults of the engine: a caller that sets one
  -- to 0 would turn the read in key order off and read every by_time row of the kind. A setting of this SELECT wins
  -- over the caller's; on the inner SELECT the three have no effect (measured).
  (SELECT groupArray((created_at, id8, pk4)) FROM (
     SELECT DISTINCT created_at, id8, pk4 FROM bigbrotr.by_time WHERE kind = {kind:UInt16}
     ORDER BY created_at DESC, id8 DESC, pk4 DESC LIMIT 100)
   SETTINGS read_in_order_use_buffering = 0, max_block_size = 1024,   -- a block is one granule of by_time
            optimize_read_in_order = 1, query_plan_read_in_order = 1, query_plan_enable_optimizations = 1) AS n
SELECT lower(hex(e.id)) AS id, lower(hex(e.pubkey)) AS pubkey, e.kind AS kind, e.created_at AS created_at,
       e.tags AS tags, if(e.level = 'full', e.content, NULL) AS content,
       if(e.level = 'meta', NULL, lower(hex(e.sig))) AS sig, e.level AS level, e.content_len AS content_len, e.ins AS ins
FROM bigbrotr.events AS e FINAL
-- One key range of events per locator row: the kind, the pubkey prefix pk4, and created_at, which the engine takes
-- from the tuple in has(n, ...). It finds no key range through substring(pubkey, 1, 4) or an array of prefixes, only
-- through a constant prefix in startsWith: so one term per row, and the rows read do not grow with the kind. A row of
-- n that does not exist is a tuple of zeros: its range holds no row of n.
WHERE e.kind = {kind:UInt16}
  AND (startsWith(e.pubkey, n[1].3) OR startsWith(e.pubkey, n[2].3) OR startsWith(e.pubkey, n[3].3)
       OR startsWith(e.pubkey, n[4].3) OR startsWith(e.pubkey, n[5].3) OR startsWith(e.pubkey, n[6].3)
       OR startsWith(e.pubkey, n[7].3) OR startsWith(e.pubkey, n[8].3) OR startsWith(e.pubkey, n[9].3)
       OR startsWith(e.pubkey, n[10].3) OR startsWith(e.pubkey, n[11].3) OR startsWith(e.pubkey, n[12].3)
       OR startsWith(e.pubkey, n[13].3) OR startsWith(e.pubkey, n[14].3) OR startsWith(e.pubkey, n[15].3)
       OR startsWith(e.pubkey, n[16].3) OR startsWith(e.pubkey, n[17].3) OR startsWith(e.pubkey, n[18].3)
       OR startsWith(e.pubkey, n[19].3) OR startsWith(e.pubkey, n[20].3) OR startsWith(e.pubkey, n[21].3)
       OR startsWith(e.pubkey, n[22].3) OR startsWith(e.pubkey, n[23].3) OR startsWith(e.pubkey, n[24].3)
       OR startsWith(e.pubkey, n[25].3) OR startsWith(e.pubkey, n[26].3) OR startsWith(e.pubkey, n[27].3)
       OR startsWith(e.pubkey, n[28].3) OR startsWith(e.pubkey, n[29].3) OR startsWith(e.pubkey, n[30].3)
       OR startsWith(e.pubkey, n[31].3) OR startsWith(e.pubkey, n[32].3) OR startsWith(e.pubkey, n[33].3)
       OR startsWith(e.pubkey, n[34].3) OR startsWith(e.pubkey, n[35].3) OR startsWith(e.pubkey, n[36].3)
       OR startsWith(e.pubkey, n[37].3) OR startsWith(e.pubkey, n[38].3) OR startsWith(e.pubkey, n[39].3)
       OR startsWith(e.pubkey, n[40].3) OR startsWith(e.pubkey, n[41].3) OR startsWith(e.pubkey, n[42].3)
       OR startsWith(e.pubkey, n[43].3) OR startsWith(e.pubkey, n[44].3) OR startsWith(e.pubkey, n[45].3)
       OR startsWith(e.pubkey, n[46].3) OR startsWith(e.pubkey, n[47].3) OR startsWith(e.pubkey, n[48].3)
       OR startsWith(e.pubkey, n[49].3) OR startsWith(e.pubkey, n[50].3) OR startsWith(e.pubkey, n[51].3)
       OR startsWith(e.pubkey, n[52].3) OR startsWith(e.pubkey, n[53].3) OR startsWith(e.pubkey, n[54].3)
       OR startsWith(e.pubkey, n[55].3) OR startsWith(e.pubkey, n[56].3) OR startsWith(e.pubkey, n[57].3)
       OR startsWith(e.pubkey, n[58].3) OR startsWith(e.pubkey, n[59].3) OR startsWith(e.pubkey, n[60].3)
       OR startsWith(e.pubkey, n[61].3) OR startsWith(e.pubkey, n[62].3) OR startsWith(e.pubkey, n[63].3)
       OR startsWith(e.pubkey, n[64].3) OR startsWith(e.pubkey, n[65].3) OR startsWith(e.pubkey, n[66].3)
       OR startsWith(e.pubkey, n[67].3) OR startsWith(e.pubkey, n[68].3) OR startsWith(e.pubkey, n[69].3)
       OR startsWith(e.pubkey, n[70].3) OR startsWith(e.pubkey, n[71].3) OR startsWith(e.pubkey, n[72].3)
       OR startsWith(e.pubkey, n[73].3) OR startsWith(e.pubkey, n[74].3) OR startsWith(e.pubkey, n[75].3)
       OR startsWith(e.pubkey, n[76].3) OR startsWith(e.pubkey, n[77].3) OR startsWith(e.pubkey, n[78].3)
       OR startsWith(e.pubkey, n[79].3) OR startsWith(e.pubkey, n[80].3) OR startsWith(e.pubkey, n[81].3)
       OR startsWith(e.pubkey, n[82].3) OR startsWith(e.pubkey, n[83].3) OR startsWith(e.pubkey, n[84].3)
       OR startsWith(e.pubkey, n[85].3) OR startsWith(e.pubkey, n[86].3) OR startsWith(e.pubkey, n[87].3)
       OR startsWith(e.pubkey, n[88].3) OR startsWith(e.pubkey, n[89].3) OR startsWith(e.pubkey, n[90].3)
       OR startsWith(e.pubkey, n[91].3) OR startsWith(e.pubkey, n[92].3) OR startsWith(e.pubkey, n[93].3)
       OR startsWith(e.pubkey, n[94].3) OR startsWith(e.pubkey, n[95].3) OR startsWith(e.pubkey, n[96].3)
       OR startsWith(e.pubkey, n[97].3) OR startsWith(e.pubkey, n[98].3) OR startsWith(e.pubkey, n[99].3)
       OR startsWith(e.pubkey, n[100].3))
  -- prefixes collide: the row decides
  AND has(n, (e.created_at, substring(e.id, 1, 8), substring(e.pubkey, 1, 4)))
ORDER BY created_at DESC, id
SETTINGS do_not_merge_across_partitions_select_final = 1
COMMENT 'The newest 100 events of kind {kind}, newest first, as bb.event: the newest 100 rows of by_time, each read on its own events key range. Older events of a kind: bb.event with the kind and a created_at range.';

CREATE OR REPLACE VIEW bb.tagged (
  id         String COMMENT 'Event id, lower-case hex.',
  kind       UInt16 COMMENT 'Event kind.',
  pubkey     String COMMENT 'Public key of the author, lower-case hex.',
  created_at UInt64 COMMENT 'The time the author wrote, Unix seconds, as signed.'
) AS
SELECT lower(hex(e.id)) AS id, e.kind AS kind, lower(hex(e.pubkey)) AS pubkey, e.created_at AS created_at
FROM bigbrotr.events AS e FINAL
WHERE (e.kind, e.created_at, substring(e.pubkey, 1, 4), substring(e.id, 1, 4)) IN
      (SELECT kind, created_at, pk4, id4 FROM bigbrotr.tags WHERE name = {name:String} AND value = {value:String})
  -- a prefix only narrows: the tags of the event decide
  AND arrayExists(t -> t[1] = {name:String} AND t[2] = {value:String}, e.tags)
SETTINGS do_not_merge_across_partitions_select_final = 1
COMMENT 'The events with the single-letter tag {name} = {value}, through the tags locator. Events at level meta keep no tags.';

-- bb.coverage and bb.presence read the sessions of every address that the relay map counts as the relay. A removed
-- window is a month of a prune_log row of the form months, the one form of v0.3: its arg is the JSON array of the
-- months, as mon(created_at) values (docs/spec/data.md#prune). The forms of v0.4 and v0.5 add their windows here.

CREATE OR REPLACE VIEW bb.coverage (
  t_from   UInt64 COMMENT 'Start of a covered created_at window, included, Unix seconds.',
  t_to     UInt64 COMMENT 'End of the window, excluded.',
  sessions UInt64 COMMENT 'Closed sessions whose written windows make up the window.'
) AS
WITH
  target AS (SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) FROM bigbrotr.relays
             WHERE url = {relay_url:String}),
  addresses AS (SELECT id FROM bigbrotr.relays
                WHERE dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) IN target),
  removed AS (SELECT arrayJoin(JSONExtract(arg, 'Array(UInt32)')) AS m FROM bigbrotr.prune_log FINAL
              WHERE what = 'months'),
  -- the removed months as created_at windows, sorted: [0, 2020-01-01) for 0, [2040-01-01, 2^64) for 1
  cuts AS (SELECT arraySort(groupUniqArray(multiIf(m = 0, (toUInt64(0), toUInt64(1577836800)),
                                                   m = 1, (toUInt64(2208988800), toUInt64(18446744073709551615)),
                                                   (toUInt64(toUnixTimestamp(toDateTime(toDate(concat(toString(m), '01'), 'UTC'), 'UTC'))),
                                                    toUInt64(toUnixTimestamp(toDateTime(addMonths(toDate(concat(toString(m), '01'), 'UTC'), 1), 'UTC'))))))) AS c
           FROM removed),
  -- each written window less its saturated seconds and the removed months
  pieces AS (
    SELECT arrayJoin(arrayFilter(p -> p.1 < p.2,
             arrayMap((f, t) -> (greatest(f, s.t_from), least(t, s.t_to)),
                      arrayConcat([s.t_from], arrayMap(c -> c.2, cut)),
                      arrayConcat(arrayMap(c -> c.1, cut), [s.t_to])))) AS p,
           p.1 AS t_from, p.2 AS t_to, s.id AS session
    FROM (SELECT id, t_from, t_to,
                 arraySort(arrayConcat(
                   arrayFilter(c -> c.2 > t_from AND c.1 < t_to, (SELECT c FROM cuts)),
                   -- a saturated second inside a removed month is already cut
                   arrayMap(x -> (x, x + 1),
                            arrayFilter(x -> x >= t_from AND x < t_to
                                             AND NOT arrayExists(c -> x >= c.1 AND x < c.2, (SELECT c FROM cuts)),
                                        arrayDistinct(JSONExtract(filter, 'saturated', 'Array(Tuple(second UInt64, kinds Array(UInt16)))').second))))) AS cut
          FROM bigbrotr.sessions FINAL
          WHERE relay IN addresses AND toString(method) = {method:String} AND toString(access) = {access:String}
            AND method IN ('req', 'neg') AND status != 'open' AND t_from < t_to) AS s),
  -- the pieces in order; a piece that starts after every earlier end starts a new window
  ordered AS (SELECT t_from, t_to, session,
                     max(t_to) OVER (ORDER BY t_from, t_to ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) AS reach
              FROM pieces),
  grouped AS (SELECT t_from, t_to, session,
                     sum(if(t_from > reach OR reach = 0, 1, 0)) OVER (ORDER BY t_from, t_to ROWS UNBOUNDED PRECEDING) AS g
              FROM ordered)
SELECT min(t_from) AS t_from, max(t_to) AS t_to, uniqExact(session) AS sessions
FROM grouped GROUP BY g ORDER BY t_from
COMMENT 'The created_at windows that the closed {method} sessions with access {access} covered on the relay {relay_url} and its aliases: the union of their written windows, less their saturated seconds and the removed months. A window not listed is not covered.';

-- The presence rule of v0.3 (docs/spec/data.md#presence), for one canonical relay or, with relay_url = '', for every
-- relay that collect read up to {at}: a session started, or a connection row of collect in checks.
CREATE OR REPLACE VIEW bb.presence (
  id           String                  COMMENT 'Event id, lower-case hex.',
  relay_url    String                  COMMENT 'The canonical relay (relay map).',
  presence     String                  COMMENT 'served, announced (only NIP-77 announcements), absent, or unknown at the instant at.',
  reason       String                  COMMENT 'For unknown: not_asked, refused, not_provable, restricted_kind or removed; else empty.',
  absent_as_of Nullable(DateTime64(3)) COMMENT 'For absent: the end of the session that proves it; else NULL.',
  cause        String                  COMMENT 'The removal cause of a removal proof (from v0.5); else empty.',
  proof        String                  COMMENT 'The evidence as JSON: the first sighting, the proving or refused session, or the prune_log row; {} when there is none.'
) AS
WITH
  {at:DateTime64(3)} AS t,
  unhex({id:String}) AS eid,
  -- the event: its body, else its locator row when the body was removed
  e AS (SELECT kind, created_at FROM (
          SELECT kind, created_at, 0 AS pref FROM bb.event_by_id(id = {id:String})
          UNION ALL
          SELECT kind, created_at, 1 AS pref FROM bigbrotr.id_index WHERE id8 = substring(eid, 1, 8))
        ORDER BY pref, created_at LIMIT 1),
  (SELECT count() FROM e) AS known,
  (SELECT any(created_at) FROM e) AS ca,
  (SELECT any(kind) FROM e) AS k,
  -- the newest action that removed the month of created_at, if any
  removal AS (SELECT id, what, at FROM bigbrotr.prune_log FINAL
              WHERE what = 'months'
                AND has(JSONExtract(arg, 'Array(UInt32)'),
                        toUInt32(multiIf(ca < 1577836800, 0, ca >= 2208988800, 1,
                                         toYYYYMM(toDateTime(least(ca, 4294967295), 'UTC')))))
              ORDER BY at DESC LIMIT 1),
  (SELECT count() FROM removal) AS removed,
  (SELECT toUInt16(toDate(any(at), 'UTC')) FROM removal) AS removed_day,
  ifNull((SELECT toJSONString(CAST(tuple(tuple(any(id), toString(any(what)), toUnixTimestamp64Milli(any(at)))),
                                   'Tuple(prune Tuple(id UInt64, what String, at_ms Int64))')) FROM removal), '{}')
    AS removal_proof,
  rs AS (SELECT DISTINCT c FROM (
           SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) AS c
           FROM bigbrotr.sessions WHERE {relay_url:String} = '' AND started <= t
           UNION ALL
           SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) AS c
           FROM bigbrotr.checks WHERE {relay_url:String} = '' AND method >= 128 AND relay != 0 AND at <= t
           UNION ALL
           SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) AS c
           FROM bigbrotr.relays WHERE url = {relay_url:String} AND {relay_url:String} != '')),
  addr AS (SELECT id AS a, dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) AS c
           FROM bigbrotr.relays WHERE c IN rs),
  -- sightings up to the instant; after a removal only those written after its day count
  sight AS (SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) AS c,
                   countIf(method NOT IN ('neg', 'neg_auth')) AS served,
                   countIf(method IN ('neg', 'neg_auth')) AS announced,
                   argMin(tuple(replaceOne(toString(method), '_auth', ''),
                                if(endsWith(toString(method), '_auth'), 'auth', 'anon'), src,
                                toUnixTimestamp64Milli(first_seen)),
                          tuple(method IN ('neg', 'neg_auth'), first_seen)) AS first
            FROM (SELECT relay, method, src, min(first_seen) AS first_seen, min(ins) AS ins
                  FROM bigbrotr.sightings WHERE created_at = ca AND id = eid AND known = 1
                  GROUP BY relay, method, src)
            WHERE first_seen <= t AND (removed = 0 OR ins > removed_day) AND c IN rs
            GROUP BY c),
  -- the closed history sessions up to the instant, each with what it says about created_at
  sess AS (SELECT c, id, method, access, t_from, t_to, status, ended,
                  -- the kind is skipped: in skipped, or outside kept
                  if(JSONHas(filter, 'kept'), NOT has(JSONExtract(filter, 'kept', 'Array(UInt16)'), k),
                     has(JSONExtract(filter, 'skipped', 'Array(UInt16)'), k)) AS skipped,
                  has(JSONExtract(filter, 'saturated', 'Array(Tuple(second UInt64, kinds Array(UInt16)))').second, ca)
                    AS saturated,
                  -- the asked window: since and until of the filter, both included
                  ca >= JSONExtractUInt(filter, 'since')
                    AND (NOT JSONHas(filter, 'until') OR ca <= JSONExtractUInt(filter, 'until')) AS asked,
                  t_from <= ca AND ca < t_to AND NOT skipped AND NOT saturated AS proves
           FROM (SELECT s.*, x.c AS c FROM bigbrotr.sessions AS s FINAL INNER JOIN addr AS x ON x.a = s.relay
                 WHERE s.relay IN (SELECT a FROM addr))
           WHERE known = 1 AND method IN ('req', 'neg') AND status != 'open' AND ended <= t),
  facts AS (SELECT c,
                   countIf(proves) AS proving,
                   maxIf(ended, proves) AS absent_at,
                   argMaxIf(tuple(id, toString(method), toString(access), t_from, t_to, toString(status),
                                  toUnixTimestamp64Milli(ended)), ended, proves) AS proving_session,
                   countIf(asked AND (status = 'inconsistent' OR skipped OR saturated)) AS unprovable,
                   argMaxIf(tuple(id, toString(method), toString(access), t_from, t_to, toString(status),
                                  toUnixTimestamp64Milli(ended)), ended,
                            asked AND (status = 'inconsistent' OR skipped OR saturated)) AS unprovable_session,
                   countIf(asked AND status IN ('refused_auth', 'refused_size', 'refused_age')) AS refusals,
                   argMaxIf(tuple(id, toString(method), toString(access), t_from, t_to, toString(status),
                                  toUnixTimestamp64Milli(ended)), ended,
                            asked AND status IN ('refused_auth', 'refused_size', 'refused_age')) AS refused_session
            FROM sess GROUP BY c),
  -- the four restricted kinds of docs/spec/collect.md#restricted: no session proves their absence
  has([4, 1059, 78, 30078], k) AS restricted,
  'Tuple(session Tuple(id UInt64, method String, access String, t_from UInt64, t_to UInt64, status String, ended_ms Int64))'
    AS session_json
SELECT lower({id:String}) AS id, u.url AS relay_url,
       multiIf(g.served > 0, 'served', g.announced > 0, 'announced', removed > 0 OR restricted, 'unknown',
               f.proving > 0, 'absent', 'unknown') AS presence,
       multiIf(presence != 'unknown', '', removed > 0, 'removed', restricted, 'restricted_kind',
               f.unprovable > 0, 'not_provable', f.refusals > 0, 'refused', 'not_asked') AS reason,
       if(presence = 'absent', f.absent_at, NULL) AS absent_as_of,
       '' AS cause,
       multiIf(presence IN ('served', 'announced'),
                 toJSONString(CAST(tuple(g.first),
                                   'Tuple(sighting Tuple(method String, access String, src UInt16, first_seen_ms Int64))')),
               presence = 'absent', toJSONString(CAST(tuple(f.proving_session), session_json)),
               reason = 'removed', removal_proof,
               reason = 'not_provable', toJSONString(CAST(tuple(f.unprovable_session), session_json)),
               reason = 'refused', toJSONString(CAST(tuple(f.refused_session), session_json)),
               '{}') AS proof
FROM rs
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS u ON u.id = rs.c
LEFT JOIN sight AS g ON g.c = rs.c
LEFT JOIN facts AS f ON f.c = rs.c
WHERE known = 1
SETTINGS join_use_nulls = 0
COMMENT 'Did the relay {relay_url} have the event {id} at the instant {at}: served, announced, absent (with the end of the proving session) or unknown (with its reason), and the proof. relay_url = '''' gives every relay that collect read up to {at}: bb.presence_of.';

CREATE OR REPLACE VIEW bb.presence_of (
  id           String                  COMMENT 'Event id, lower-case hex.',
  relay_url    String                  COMMENT 'The canonical relay (relay map).',
  presence     String                  COMMENT 'served, announced, absent or unknown at the instant at.',
  reason       String                  COMMENT 'For unknown: not_asked, refused, not_provable, restricted_kind or removed; else empty.',
  absent_as_of Nullable(DateTime64(3)) COMMENT 'For absent: the end of the session that proves it; else NULL.',
  cause        String                  COMMENT 'The removal cause of a removal proof (from v0.5); else empty.',
  proof        String                  COMMENT 'The evidence as JSON, as in bb.presence.'
) AS
SELECT * FROM bb.presence(relay_url = '', id = {id:String}, at = {at:DateTime64(3)})
COMMENT 'The presence of the event {id} at the instant {at} on every relay that collect read up to then, one row per canonical relay: the summary of an event counts these rows.';
