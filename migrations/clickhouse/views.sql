-- All of ClickHouse that keeps no row (docs/spec/data.md#views-file): the dictionary of the relay map and the views.
-- migrate runs this file whole, after the tables, on an installation that has it with other statements, so a change here
-- keeps every row. A view that an earlier content of this file made and this one does not name goes away then. Who reads
-- what stands in access.sql.
-- migrate puts the name of its database in place of every bigbrotr. of a statement, so the source query of the dictionary
-- reads the table of its own database. The views go to bb, which in a test database D is D itself with the prefix bb_
-- (D.bb_event), so that the drop of D removes them.
-- Each statement is safe to run again.

-- The loaded map: an address without a row is its own canonical relay. The source user canon_loader is defined in
-- deploy/clickhouse/users.d, never here. OR REPLACE, as for a view: a dictionary holds no row of the record, and a
-- run again leaves exactly the definition of this file, never an older one.
-- version: that of the loaded map, the same in each row, so that a job knows by which map its statements count.
CREATE OR REPLACE DICTIONARY canon (relay UInt64, canonical UInt32, version UInt32)   -- a simple dictionary key is UInt64
PRIMARY KEY relay
SOURCE(CLICKHOUSE(USER 'canon_loader'
                  QUERY 'SELECT toUInt64(relay), argMax(canonical, version), (SELECT max(version) FROM bigbrotr.relay_canon)
                         FROM bigbrotr.relay_canon GROUP BY relay'))
-- LIFETIME(0): the dictionary never reloads by itself.
LAYOUT(HASHED()) LIFETIME(0);

-- Not a view of bb: the relays of the current kind 10002 of each author
CREATE OR REPLACE VIEW relay_list AS
SELECT pubkey, url, if(l.marker = 'other', '', toString(l.marker)) AS marker FROM bigbrotr.write_relay_span AS l FINAL
WHERE t_to = 18446744073709551615 AND url != '';

-- Not a view of bb: the kinds whose events make no author (docs/spec/statistics.md#author-kind)
CREATE OR REPLACE VIEW one_time_kinds AS SELECT kind FROM bigbrotr.kinds WHERE has(marks, 'one_time_key');

-- The read-only SQL surface (docs/spec/data.md#views, docs/spec/data.md#presence).

CREATE DATABASE IF NOT EXISTS bb;

-- Scan views. Each merges with FINAL per partition, so its memory is bounded by the largest month
-- (docs/spec/data.md#exact-counts). A filter on a hex column reads every row the view covers: give a kind and a
-- created_at range, or use a lookup view.

CREATE OR REPLACE VIEW bb.event (
  id          String                                       COMMENT 'Event id, lower-case hex.',
  pubkey      String                                       COMMENT 'Public key of the author, lower-case hex.',
  kind        UInt16                                       COMMENT 'Event kind.',
  created_at  UInt64                                       COMMENT 'The time the author wrote, Unix seconds, as signed: any value up to 2^64 - 1.',
  tags        Array(Array(String))                         COMMENT 'The tags; at level meta only the first d of an addressable kind and the first expiration.',
  content     Nullable(String)                             COMMENT 'The content; NULL unless level = full.',
  sig         Nullable(String)                             COMMENT 'Signature, lower-case hex; NULL at level meta.',
  level       Enum8('meta' = 10, 'lean' = 20, 'full' = 30) COMMENT 'Storage level: full keeps everything, lean drops content, meta also drops sig and the tags but d and expiration.',
  received_bytes UInt32                                     COMMENT 'Bytes of content as received, at every level.',
  insert_day  Date                                         COMMENT 'The UTC day the first body row of this id at its level entered.',
  deletion_requested Nullable(Bool)                        COMMENT 'The author asked to delete it (NIP-09), by a request that entered up to as_of of deletion in bb.derived_state; NULL before the first such day.',
  expired     Bool                                         COMMENT 'Its expiration tag (NIP-40) is in the past now.',
  vanish_requested Nullable(Bool)                          COMMENT 'The author asked every relay to vanish (NIP-62, ALL_RELAYS) at or after created_at; NULL as in deletion_requested.'
) AS
WITH (SELECT max(done_ins) > 0 FROM bigbrotr.derived_state FINAL WHERE tbl = 'deletion') AS asked
SELECT lower(hex(e.id)) AS id, lower(hex(e.pubkey)) AS pubkey, e.kind AS kind, e.created_at AS created_at,
       e.tags AS tags, if(e.level = 'full', e.content, NULL) AS content,
       if(e.level = 'meta', NULL, lower(hex(e.sig))) AS sig, e.level AS level, e.content_len AS received_bytes,
       toDate(e.ins) AS insert_day,
       -- The marks (docs/spec/data.md#current-state). Each is a subquery of its own, never a join of the view: a query
       -- that does not name a mark reads nothing for it. The join kind puts deletion, not the events, in memory.
       toBool(if(asked, e.kind != 5 AND (
            (substring(e.id, 1, 32), e.pubkey) IN (SELECT target, author FROM bigbrotr.deletion WHERE tk = 'e')
            OR ifNull((SELECT max(d.del_ca) FROM bigbrotr.deletion AS d
                       WHERE d.tk = 'a' AND d.target != '' AND d.target = e.coordinate AND d.author = e.pubkey)
                      >= e.created_at, false)), NULL)) AS deletion_requested,
       -- a number of more than 19 digits is never in the past, and 0 is no expiration
       toBool(match(arrayFirst(t -> t[1] = 'expiration', e.tags)[2] AS expiration, '^0*[1-9][0-9]{0,18}$')
              AND toUInt64OrZero(expiration) <= toUnixTimestamp(now())) AS expired,
       toBool(if(asked, ifNull((SELECT max(d.del_ca) FROM bigbrotr.deletion AS d
                                WHERE d.tk = 'v' AND d.scope = '' AND d.author = e.pubkey)
                               >= e.created_at, false), NULL)) AS vanish_requested
FROM (SELECT *, if(kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999,
                concat(toString(kind), ':', lower(hex(pubkey)), ':',
                       if(kind >= 30000, arrayFirst(t -> t[1] = 'd', tags)[2], '')), '') AS coordinate
      FROM bigbrotr.events FINAL) AS e
SETTINGS do_not_merge_across_partitions_select_final = 1, correlated_subqueries_default_join_kind = 'left'
COMMENT 'One row per event id. Slow: give a kind and a created_at range; one id is bb.event_by_id. content is NULL unless level = full. Exact: rows merged with FINAL, per month.';

-- Not a view of bb: each address of the registry with its URL, and that of the relay that it counts as.
CREATE OR REPLACE VIEW relay_names AS
WITH known AS (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id)
SELECT a.id AS id, a.url AS url, c.url AS relay
FROM known AS a INNER JOIN known AS c ON c.id = dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(a.id), a.id);

CREATE OR REPLACE VIEW bb.presence_change (
  id         String        COMMENT 'Event id, lower-case hex.',
  created_at UInt64        COMMENT 'created_at of the event, Unix seconds.',
  kind       UInt16        COMMENT 'Kind of the event.',
  relay      String        COMMENT 'The canonical relay: the address, or the relay it is an alias of (relay map).',
  url        String        COMMENT 'The address that was read. Each address of a relay has changes of its own.',
  seq        UInt16        COMMENT '0: the event appeared at the address; each change after it adds one.',
  change     Enum8('appeared' = 0, 'vanished' = 1) COMMENT 'What changed.',
  method     String        COMMENT 'How it was noticed: live as it came, req by a reading, neg announced by NIP-77 and not served, import by an import. A change that was noticed in two ways has two rows.',
  access     String        COMMENT 'anon, or auth: noticed after a login (NIP-42).',
  import_id  Nullable(UInt16) COMMENT 'The import that brought the row; NULL for what this installation noticed.',
  noticed_at DateTime64(3) COMMENT 'When it was noticed first, UTC milliseconds. The change itself can be older: bb.reading says when nobody looked.',
  insert_day Date          COMMENT 'The UTC day on which the first such row entered.'
) AS
-- grouped by numbers, and the names joined after it: a group with a text takes twice the CPU and spills sooner
SELECT lower(hex(g.id)) AS id, g.created_at AS created_at, g.kind AS kind, r.relay AS relay, r.url AS url, g.seq AS seq,
       CAST(toInt8(g.seq % 2), 'Enum8(\'appeared\' = 0, \'vanished\' = 1)') AS change, toString(g.method) AS method, toString(g.access) AS access,
       nullIf(g.import_id, 0) AS import_id, CAST(g.noticed_at AS DateTime64(3)) AS noticed_at, toDate(g.insert_day) AS insert_day
FROM (SELECT p.created_at AS created_at, p.id AS id, p.relay AS address, p.seq AS seq, p.method AS method, p.access AS access,
             p.import_id AS import_id, CAST(any(p.kind) AS UInt16) AS kind, min(p.noticed_at) AS noticed_at,
             min(p.insert_day) AS insert_day
      FROM bigbrotr.presence_changes AS p
      GROUP BY p.created_at, p.id, p.relay, p.seq, p.method, p.access, p.import_id) AS g
INNER JOIN bigbrotr.relay_names AS r ON r.id = g.address
COMMENT 'One row for each time that an event appeared at an address of a relay or vanished from it, by how that was noticed. Whether a relay has an event at some moment is bb.presence. Slow: give a kind and a created_at range; one event is bb.presence_changes_of. Exact: grouped by the key.';

-- What the latest NIP-11 document of each address states, for bb.relay: an address whose latest check got no
-- document has no row. Not a view of bb.
CREATE OR REPLACE VIEW nip11_facts AS
SELECT l.relay AS relay, d.facts AS facts
FROM (SELECT relay, argMax(tuple(doc), at).1 AS doc   -- a tuple: argMax itself skips a NULL
      FROM bigbrotr.relay_latest WHERE type = 'nip11' GROUP BY relay) AS l
INNER JOIN (SELECT sha256, argMax(facts, rule_version) AS facts FROM bigbrotr.docs GROUP BY sha256) AS d
        ON d.sha256 = l.doc;

CREATE OR REPLACE VIEW bb.relay (
  relay_id          UInt32                   COMMENT 'Registry number of the address.',
  url               String                   COMMENT 'The address: canonical URL with its path.',
  relay             String                   COMMENT 'The relay that the address counts as in every other view (relay map): url itself unless an alias.',
  network           Enum8('clearnet' = 1, 'tor' = 2, 'i2p' = 3, 'loki' = 4, 'import' = 5) COMMENT 'Network of the address; import for the pseudo relay of an import.',
  state             Nullable(Enum8('active' = 1, 'dormant' = 2, 'alias' = 3, 'blocked' = 4)) COMMENT 'State from the latest relay_state_log row; NULL when the address has none.',
  state_reason      Nullable(String)         COMMENT 'Reason of the latest row that changed the state, such as down-7d or refused-30d for a dormant relay; NULL when no row did.',
  health            Nullable(Enum8('up' = 1, 'down' = 2, 'unknown' = 3)) COMMENT 'Health from the latest relay_state_log row; NULL when the address has none.',
  round_outcome     Nullable(Enum8('answered' = 1, 'limited' = 2, 'failed' = 3, 'refused' = 4, 'unknown' = 5)) COMMENT 'Outcome of the latest census round that changed it; NULL when no round wrote a row.',
  alias_of          Nullable(String)         COMMENT 'The canonical relay of the target when state = alias, else NULL.',
  discovered_at     DateTime64(3)            COMMENT 'When the address entered the registry, UTC milliseconds.',
  discovered_source String                   COMMENT 'Where the address was found first.',
  software          Nullable(String)         COMMENT 'The software that the latest NIP-11 document of the address states; NULL with no document, or when it states none.',
  version           Nullable(String)         COMMENT 'The version that the same document states.'
) AS
SELECT r.id AS relay_id, r.url AS url, c.url AS relay, r.network AS network,
       CAST(nullIf(toString(l.state), '')
            AS Nullable(Enum8('active' = 1, 'dormant' = 2, 'alias' = 3, 'blocked' = 4))) AS state,
       nullIf(toString(l.state_reason), '') AS state_reason,
       CAST(nullIf(toString(l.health), '')
            AS Nullable(Enum8('up' = 1, 'down' = 2, 'unknown' = 3))) AS health,
       CAST(nullIf(toString(l.round_outcome), '')
            AS Nullable(Enum8('answered' = 1, 'limited' = 2, 'failed' = 3, 'refused' = 4, 'unknown' = 5)))
         AS round_outcome,
       if(l.state = 'alias', a.url, NULL) AS alias_of, r.discovered_at AS discovered_at,
       toString(r.discovered_source) AS discovered_source,
       JSONExtract(f.facts, 'software', 'Nullable(String)') AS software,
       JSONExtract(f.facts, 'version', 'Nullable(String)') AS version
FROM bigbrotr.relays AS r FINAL
LEFT JOIN (SELECT relay, argMax(to_state, at) AS state, argMaxIf(reason, at, from_state != to_state) AS state_reason,
                  argMax(health, at) AS health, argMax(round_outcome, at) AS round_outcome,
                  argMax(alias_of, at) AS alias_of
           FROM bigbrotr.relay_state_log GROUP BY relay) AS l ON l.relay = r.id
LEFT JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS c
       ON c.id = dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(r.id), r.id)
LEFT JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS a
       ON a.id = dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(l.alias_of), l.alias_of)
LEFT JOIN bigbrotr.nip11_facts AS f ON f.relay = r.id
SETTINGS join_use_nulls = 0
COMMENT 'One row per relay address, with its latest state. url is the address; relay applies the relay map.';

CREATE OR REPLACE VIEW bb.reading (
  url          String                        COMMENT 'The address that was read (no relay map: the address is the fact).',
  relay_id     UInt32                        COMMENT 'Registry number of the address.',
  started_at   DateTime64(3)                 COMMENT 'When the reading began, UTC milliseconds.',
  ended_at     DateTime64(3)                 COMMENT 'When it ended, or the last time that it was written while it went on.',
  method       String                        COMMENT 'live: it heard what came from started_at to ended_at; req: the past, in pages; neg: the past, its ids compared by NIP-77.',
  access       String                        COMMENT 'anon, or auth: after a login (NIP-42).',
  kinds        Array(Tuple(first UInt16, last UInt16)) COMMENT 'The kinds that were asked, as runs (first, last), both included.',
  t_from       Nullable(UInt64)              COMMENT 'req, neg: start of the created_at that was asked, included, Unix seconds.',
  t_to         Nullable(UInt64)              COMMENT 'req, neg: its end, excluded.',
  reached      Nullable(UInt64)              COMMENT 'req, neg: all from here up to t_to was read but the seconds of unread, and nothing below it.',
  unread       Array(UInt64)                 COMMENT 'Seconds with more events than the relay shows in an answer: of these the reading says nothing.',
  outcome      Enum8('complete' = 1, 'interrupted' = 2, 'refused' = 3) COMMENT 'complete: it got to its end; refused: the relay said no.',
  reason       Nullable(String)              COMMENT 'Why it is not complete: a word of NIP-01 that the relay sent, or one of ours (connection-lost, no-answer, gave-nothing, too-old, too-large, bad-events, turn-over, stopped, paused).',
  received     UInt64                        COMMENT 'Events of the answers.',
  compared     UInt64                        COMMENT 'Copies known before that it judged: still there, or vanished.',
  rejected     Map(String, UInt32)           COMMENT 'Events that were not stored, by reason.',
  unserved     UInt32                        COMMENT 'Announced by NIP-77, asked for, and not served.',
  served_by_id UInt32                        COMMENT 'Not in the answers, and served when asked by id.',
  unanswered   UInt32                        COMMENT 'Copies known before that did not come, and the relay gave no answer when it was asked for them by id: nothing changes for them.',
  bytes        UInt64                        COMMENT 'Bytes received.'
) AS
SELECT r.url AS url, s.relay AS relay_id, s.started_at AS started_at, s.ended_at AS ended_at, toString(s.method) AS method, toString(s.access) AS access,
       CAST(s.kinds, 'Array(Tuple(first UInt16, last UInt16))') AS kinds,
       if(s.method = 'live', NULL, s.t_from) AS t_from, if(s.method = 'live', NULL, s.t_to) AS t_to,
       if(s.method = 'live', NULL, s.reached) AS reached, s.unread AS unread, s.outcome AS outcome, nullIf(toString(s.reason), '') AS reason,
       s.received AS received, s.compared AS compared, CAST(s.rejected, 'Map(String, UInt32)') AS rejected,
       s.unserved AS unserved, s.served_by_id AS served_by_id, s.unanswered AS unanswered, s.bytes AS bytes
FROM bigbrotr.readings AS s FINAL
LEFT JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = s.relay
SETTINGS do_not_merge_across_partitions_select_final = 1, join_use_nulls = 0
COMMENT 'One row per reading of a relay: what was asked, how far it got, and why it ended. A time that no reading reached says nothing of what the relay has. Slow: give a relay_id. Exact: rows merged with FINAL.';

CREATE OR REPLACE VIEW bb.relay_check_latest (
  relay      String        COMMENT 'The canonical relay (relay map).',
  type       Enum8('open' = 1, 'read' = 2, 'write' = 3, 'nip11' = 4, 'http' = 5, 'dns' = 6, 'ssl' = 7, 'net' = 8,
                  'geo' = 9, 'stored' = 10, 'retained' = 11) COMMENT 'The check; dns, ssl, net and geo are checks of the host of the relay.',
  checked_at DateTime64(3) COMMENT 'Start of the latest check of this type, UTC milliseconds.',
  status     Enum8('ok' = 1, 'fail' = 2, 'skip' = 3, 'unknown' = 4) COMMENT 'Result of the check.',
  reason     Nullable(String) COMMENT 'Why it failed or was skipped, from a closed list; NULL when ok.',
  ms         Nullable(UInt32) COMMENT 'Time of the check in milliseconds; NULL when not measured.',
  health     Nullable(Enum8('up' = 1, 'down' = 2, 'unknown' = 3)) COMMENT 'Health of the relay after its latest check; NULL when only its host was checked.'
) AS
-- the latest row as one tuple: argMax of a Nullable column alone would skip a NULL ms
SELECT r.url AS relay, l.type AS type, max(l.at) AS checked_at,
       argMax(tuple(l.status, toString(l.reason), l.ms), l.at) AS latest,
       latest.1 AS status, nullIf(latest.2, '') AS reason, latest.3 AS ms,
       CAST(nullIf(toString(any(h.health)), '')
            AS Nullable(Enum8('up' = 1, 'down' = 2, 'unknown' = 3))) AS health
FROM (SELECT relay, type, at, status, reason, ms FROM bigbrotr.relay_latest FINAL WHERE relay != 0
      UNION ALL
      SELECT x.id AS relay, l.type, l.at, l.status, l.reason, l.ms
      FROM bigbrotr.relay_latest AS l FINAL
      -- an ssl row is of the wss relays of its port; the one of port 0 of the relays with no public certificate. The
      -- port is the digits before the path or the end: the last group of an IPv6 host has a bracket after it
      INNER JOIN (SELECT id, any(host) AS host, argMax(url, discovered_at) AS address,
                         if(any(network) = 'clearnet' AND startsWith(address, 'wss://'),
                            toUInt16OrDefault(extract(address, '^wss://[^/]*:([0-9]+)(?:/|$)'), toUInt16(443)),
                            toUInt16(0)) AS tls_port
                  FROM bigbrotr.relays GROUP BY id) AS x ON x.host = l.host
      WHERE l.relay = 0 AND (l.type != 'ssl' OR l.port = x.tls_port)) AS l
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r
        ON r.id = dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(l.relay), l.relay)
LEFT JOIN (SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) AS c,
                  argMax(health, at) AS health
           FROM bigbrotr.relay_latest FINAL WHERE relay != 0 GROUP BY c) AS h
       ON h.c = r.id
GROUP BY r.url, l.type
SETTINGS join_use_nulls = 0
COMMENT 'The latest check of each type per canonical relay, the checks of its host included. The rows of one relay and day: bigbrotr.checks, with DISTINCT, as an equal row can be there twice.';

CREATE OR REPLACE VIEW bb.relay_health_day (
  relay       String           COMMENT 'The canonical relay (relay map).',
  day         Date             COMMENT 'The UTC day.',
  rounds      UInt16           COMMENT 'Rounds of the day that judged the relay: the sum of the five outcomes.',
  answered    UInt16           COMMENT 'Rounds that the relay answered: it was online on the day when above 0.',
  limited     UInt16           COMMENT 'Rounds in which new connections failed while an open socket delivered.',
  failed      UInt16           COMMENT 'Rounds that failed.',
  refused     UInt16           COMMENT 'Rounds that the relay refused.',
  unknown     UInt16           COMMENT 'Rounds that say nothing of the relay: the check could not run.',
  open_ok     UInt16           COMMENT 'Open checks that passed.',
  read_ok     UInt16           COMMENT 'Read checks that passed.',
  write_ok    UInt16           COMMENT 'Write checks that passed.',
  open_p50_ms Nullable(UInt32) COMMENT 'Median time of the open checks that passed, milliseconds; NULL with none.',
  read_p50_ms Nullable(UInt32) COMMENT 'Median time of the read checks that passed, milliseconds; NULL with none.',
  state       Nullable(Enum8('active' = 1, 'dormant' = 2, 'alias' = 3, 'blocked' = 4)) COMMENT 'State at the end of the day; NULL when it had none.',
  health      Nullable(Enum8('up' = 1, 'down' = 2, 'unknown' = 3)) COMMENT 'Health at the end of the day; NULL when it had none.',
  doc         Nullable(String) COMMENT 'The NIP-11 document at the end of the day: SHA-256 of its raw body, lower-case hex (bigbrotr.docs); NULL with none.',
  doc_norm    Nullable(String) COMMENT 'Hash of the same document without the fields that change at each read, lower-case hex; NULL with none.'
) AS
SELECT r.url AS relay, h.day AS day, h.rounds AS rounds, h.answered AS answered, h.limited AS limited,
       h.failed AS failed, h.refused AS refused, h.unknown AS unknown, h.open_ok AS open_ok, h.read_ok AS read_ok,
       h.write_ok AS write_ok, h.open_p50_ms AS open_p50_ms, h.read_p50_ms AS read_p50_ms,
       CAST(nullIf(toString(h.state), '')
            AS Nullable(Enum8('active' = 1, 'dormant' = 2, 'alias' = 3, 'blocked' = 4))) AS state,
       CAST(nullIf(toString(h.health), '')
            AS Nullable(Enum8('up' = 1, 'down' = 2, 'unknown' = 3))) AS health,
       lower(hex(h.doc)) AS doc, lower(hex(h.doc_norm)) AS doc_norm
-- a relay and its aliases can each have a row of one day, and medians do not add: the row of the canonical address
-- stands for the day, else the one of the alias with the most rounds
FROM (SELECT *, dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) AS canonical
      FROM bigbrotr.relay_health_day FINAL
      WHERE {relay:String} = '' OR relay IN (
        SELECT id FROM bigbrotr.relays WHERE dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) IN (
          SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) FROM bigbrotr.relays
          WHERE url = {relay:String}))
      ORDER BY relay != canonical, rounds DESC, relay
      LIMIT 1 BY canonical, day) AS h
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = h.canonical
COMMENT 'One row per ended UTC day of one relay, by its address, or of each canonical relay with an empty text: its rounds by outcome, the checks that passed, its median times, and its state, health and NIP-11 document at the end of the day.';

CREATE OR REPLACE VIEW bb.derived_state (
  table_name    String           COMMENT 'The derived table.',
  as_of         Nullable(Date)   COMMENT 'The last insert day that the table holds, UTC; NULL before the first.',
  epoch         UInt32           COMMENT 'Build epoch; a rebuild starts a new one.',
  canon         UInt32           COMMENT 'Relay map version the table was built with.',
  canon_removed Nullable(UInt32) COMMENT 'Oldest relay map version of the rows that a rebuild kept for removed months; NULL when it kept none.',
  kept_months   Array(Date)      COMMENT 'Months kept because their source was removed, each as its first day; 1970-01-01: every month before 2020; 2040-01-01: every month from 2040.',
  moved_months  Array(Date)      COMMENT 'Months that still count by an older relay map than canon, in the form of kept_months.',
  state         Enum8('ok' = 1, 'rebuilding' = 2, 'failed' = 3) COMMENT 'ok, rebuilding or failed.',
  updated       DateTime64(3)    COMMENT 'When the row was written, UTC milliseconds.'
) AS
WITH m -> multiIf(m = 0, toDate('1970-01-01'), m = 1, toDate('2040-01-01'), toDateOrZero(toString(m * 100 + 1))) AS first
SELECT toString(tbl) AS table_name, toDate(nullIf(done_ins, 0)) AS as_of, epoch, canon, canon_removed,
       arrayMap(first, d.kept_months) AS kept_months, arrayMap(first, d.moved_months) AS moved_months, state, updated
FROM bigbrotr.derived_state AS d FINAL
COMMENT 'Freshness of each derived table and the relay map version it was built with.';

-- No view may need a setting: a session with readonly = 1, that of reader_public, ignores the SETTINGS of a view. The
-- column of a LEFT JOIN that is NULL without a match is Nullable by itself.
--
-- The views of the tables that the job of a day fills: as_of is the checkpoint of the job, NULL before the first one. A
-- table with ins in its key is summed over it up to as_of: the rows of a step are in the table before the checkpoint names
-- their day.

-- Not a view of bb: the UTC days on which collect ran with provenance `off`, whole or in part. Its readings of such a day
-- wrote no copy that they found, so what they looked at proves nothing.
CREATE OR REPLACE VIEW off_days AS
SELECT DISTINCT toUInt16(arrayJoin(range(intDiv(greatest(start, 0), 86400000),
                                         least(intDiv(greatest(stop, 0) + 86399999, 86400000), 65536)))) AS off
FROM (SELECT toUnixTimestamp64Milli(at) AS start, provenance,
             leadInFrame(toUnixTimestamp64Milli(at), 1, toInt64(65536) * 86400000)
               OVER (ORDER BY at, provenance ROWS BETWEEN CURRENT ROW AND 1 FOLLOWING) AS stop
      FROM bigbrotr.config_log)
WHERE provenance = 'off';

CREATE OR REPLACE VIEW bb.author_kind (
  pubkey           String         COMMENT 'The key, lower-case hex, one-time keys included.',
  kind             UInt16         COMMENT 'Event kind.',
  events           UInt64         COMMENT 'Distinct events seen.',
  first_created_at UInt64         COMMENT 'Smallest created_at, Unix seconds, as signed.',
  last_created_at  UInt64         COMMENT 'Largest created_at, Unix seconds, as signed.',
  first_insert_day Date           COMMENT 'The insert day on which the first of them entered.',
  as_of            Nullable(Date) COMMENT 'The last insert day in the count, UTC.'
) AS
SELECT lower(hex(t.pubkey)) AS pubkey, t.kind AS kind, toUInt64(t.n) AS events,
       toUInt64(t.first_ca) AS first_created_at, toUInt64(t.last_ca) AS last_created_at, toDate(t.first_ins) AS first_insert_day,
       (SELECT toDate(nullIf(max(done_ins), 0)) FROM bigbrotr.derived_state FINAL WHERE tbl = 'author_kind') AS as_of
FROM bigbrotr.author_kind AS t FINAL
COMMENT 'The events of each key per kind. One key is faster in bb.events_of, which reads its events by the key. A key whose every event is of a kind that one-time keys sign (445, 1059) is a one-time key, no author. A removed month leaves it at the next rebuild.';

-- The current state (docs/spec/data.md#current-state): the winners, the requests, and what the current lists say.

CREATE OR REPLACE VIEW bb.current (
  kind       UInt16         COMMENT 'Event kind, replaceable or addressable.',
  pubkey     String         COMMENT 'Public key of the author, lower-case hex.',
  d          String         COMMENT 'The value of the first d tag; empty for a replaceable kind.',
  created_at UInt64         COMMENT 'created_at of the current version.',
  id         String         COMMENT 'Event id of the current version, lower-case hex.',
  versions   UInt64         COMMENT 'Versions seen that competed.',
  as_of      Nullable(Date) COMMENT 'The last insert day in the table, UTC.'
) AS
SELECT c.kind AS kind, lower(hex(c.pubkey)) AS pubkey, c.d AS d, c.w.1 AS created_at, lower(hex(bitNot(c.w.2))) AS id,
       toUInt64(c.versions) AS versions,
       (SELECT toDate(nullIf(max(done_ins), 0)) FROM bigbrotr.derived_state FINAL WHERE tbl = 'current') AS as_of
FROM bigbrotr.current AS c FINAL
COMMENT 'The current version of each replaceable and addressable event: the newest created_at, then the lowest id; a version dated over a day after its arrival does not compete. Give a kind: the table is sorted by it. A removed month leaves it at the next rebuild. The newest profile, contact list and relay list of each author stay.';

-- The rows of the current versions of one replaceable kind, for the three views below. Not a view of bb.
CREATE OR REPLACE VIEW current_rows AS
WITH (SELECT max(done_ins) > 0 FROM bigbrotr.derived_state FINAL WHERE tbl = 'deletion') AS asked
SELECT lower(hex(e.pubkey)) AS pubkey, e.created_at AS created_at, lower(hex(e.id)) AS id,
       toBool(if(asked, (substring(e.id, 1, 32), e.pubkey) IN (SELECT target, author FROM bigbrotr.deletion WHERE tk = 'e')
                        OR ifNull((SELECT max(d.del_ca) FROM bigbrotr.deletion AS d
                                   WHERE d.tk = 'a' AND d.target = e.coordinate AND d.author = e.pubkey)
                                  >= e.created_at, false), NULL)) AS deletion_requested,
       if(e.level = 'full', e.content, NULL) AS content, e.tags AS tags
FROM (SELECT *, concat(toString(kind), ':', lower(hex(pubkey)), ':') AS coordinate
      FROM bigbrotr.events FINAL
      WHERE kind = {kind:UInt16} AND (pubkey, created_at, id) IN (
        SELECT pubkey, w.1, bitNot(w.2)
        FROM (SELECT pubkey, max(w) AS w FROM bigbrotr.current WHERE kind = {kind:UInt16} GROUP BY pubkey))) AS e
SETTINGS do_not_merge_across_partitions_select_final = 1, correlated_subqueries_default_join_kind = 'left';

CREATE OR REPLACE VIEW bb.current_profile (
  pubkey     String                 COMMENT 'Public key of the author, lower-case hex.',
  created_at UInt64                 COMMENT 'The time the author wrote, Unix seconds, as signed.',
  id         String                 COMMENT 'Event id, lower-case hex.',
  deletion_requested Nullable(Bool) COMMENT 'The author asked to delete it (NIP-09), as in bb.event. An older version never takes its place.',
  content    Nullable(String)       COMMENT 'The profile as JSON text; NULL unless stored at level full.',
  tags       Array(Array(String))   COMMENT 'The tags.'
) AS
SELECT * FROM bigbrotr.current_rows(kind = 0)
COMMENT 'The current kind 0 (profile) of each author. One author is faster in bb.events_of with kinds = [0].';

CREATE OR REPLACE VIEW bb.current_follows (
  pubkey     String                 COMMENT 'Public key of the author, lower-case hex.',
  created_at UInt64                 COMMENT 'The time the author wrote, Unix seconds, as signed.',
  id         String                 COMMENT 'Event id, lower-case hex.',
  deletion_requested Nullable(Bool) COMMENT 'The author asked to delete it (NIP-09), as in bb.event. An older version never takes its place.',
  content    Nullable(String)       COMMENT 'The content; NULL unless stored at level full.',
  tags       Array(Array(String))   COMMENT 'The tags: one p tag per followed key, as written.'
) AS
SELECT * FROM bigbrotr.current_rows(kind = 3)
COMMENT 'The current kind 3 (follow list) of each author. One author is faster in bb.events_of with kinds = [3]; the pairs are in bb.follows.';

CREATE OR REPLACE VIEW bb.current_relay_list (
  pubkey     String                 COMMENT 'Public key of the author, lower-case hex.',
  created_at UInt64                 COMMENT 'The time the author wrote, Unix seconds, as signed.',
  id         String                 COMMENT 'Event id, lower-case hex.',
  deletion_requested Nullable(Bool) COMMENT 'The author asked to delete it (NIP-09), as in bb.event. An older version never takes its place.',
  content    Nullable(String)       COMMENT 'The content; NULL unless stored at level full.',
  tags       Array(Array(String))   COMMENT 'The tags: one r tag per relay, as written.'
) AS
SELECT * FROM bigbrotr.current_rows(kind = 10002)
COMMENT 'The current kind 10002 (relay list, NIP-65) of each author. One author is faster in bb.events_of with kinds = [10002]; the relays are in bb.relay_list.';

CREATE OR REPLACE VIEW bb.deletion (
  asked      Enum8('event' = 1, 'coordinate' = 2, 'vanish' = 3) COMMENT 'What the author asked for: event and coordinate are the e and a tags of a kind 5 (NIP-09), vanish is a kind 62 (NIP-62).',
  target     String           COMMENT 'event: the event id; coordinate: kind:pubkey:d; vanish: the author.',
  pubkey     String           COMMENT 'The author of the request, lower-case hex. A request marks only events of this key.',
  scope      Nullable(String) COMMENT 'vanish: ALL_RELAYS, none when the request names no relay, or the relays that it names, separated by a space; else NULL.',
  created_at UInt64           COMMENT 'The newest created_at of such a request: a coordinate and a vanish mark the events up to it.',
  as_of      Nullable(Date)   COMMENT 'The last insert day in the table, UTC.'
) AS
SELECT CAST(toInt8(t.tk) AS Enum8('event' = 1, 'coordinate' = 2, 'vanish' = 3)) AS asked,
       if(t.tk = 'a', t.target, lower(hex(t.target))) AS target, lower(hex(t.author)) AS pubkey,
       if(t.tk = 'v', if(t.scope = '', 'ALL_RELAYS', t.scope), NULL) AS scope, toUInt64(t.del_ca) AS created_at,
       (SELECT toDate(nullIf(max(done_ins), 0)) FROM bigbrotr.derived_state FINAL WHERE tbl = 'deletion') AS as_of
FROM bigbrotr.deletion AS t FINAL
COMMENT 'What each author asked to delete, and who asked to vanish. A target is as the request names it: it need not be stored, nor be an event of the author. A removed month leaves it at the next rebuild.';

CREATE OR REPLACE VIEW bb.follows (
  followed String         COMMENT 'The followed key, lower-case hex.',
  follower String         COMMENT 'The author of the current kind 3 that names it, lower-case hex.',
  as_of    Nullable(Date) COMMENT 'The last insert day in the table, UTC.'
) AS
SELECT lower(hex(target)) AS followed, lower(hex(author)) AS follower,
       (SELECT toDate(nullIf(max(done_ins), 0)) FROM bigbrotr.derived_state FINAL WHERE tbl = 'list_span') AS as_of
FROM bigbrotr.list_span FINAL
WHERE kind = 3 AND t_to = 18446744073709551615 AND target != toFixedString('', 32)
COMMENT 'The current follows: one row per valid key in the newest kind 3 of each author, no self-follow.';

CREATE OR REPLACE VIEW bb.relay_list (
  pubkey String           COMMENT 'The author of the current kind 10002, lower-case hex.',
  url    String           COMMENT 'The listed relay, in the canonical form of the URL rules.',
  relay  String           COMMENT 'The canonical relay of the URL (relay map); the URL itself when the registry does not have it.',
  marker Nullable(String) COMMENT 'read or write; NULL for a relay with no marker, which is for both.',
  as_of  Nullable(Date)   COMMENT 'The last insert day in the table, UTC.'
) AS
SELECT lower(hex(l.pubkey)) AS pubkey, l.url AS url, if(r.relay = '', l.url, r.relay) AS relay,
       nullIf(toString(l.marker), '') AS marker,
       (SELECT toDate(nullIf(max(done_ins), 0)) FROM bigbrotr.derived_state FINAL WHERE tbl = 'write_relay_span') AS as_of
FROM bigbrotr.relay_list AS l
LEFT JOIN (SELECT a.url AS url, any(c.url) AS relay
           FROM bigbrotr.relays AS a
           INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS c
                   ON c.id = dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(a.id), a.id)
           GROUP BY a.url) AS r ON r.url = l.url
SETTINGS join_use_nulls = 0
COMMENT 'The relays of the current kind 10002 of each author (NIP-65).';

CREATE OR REPLACE VIEW bb.write_relay_span (
  pubkey     String           COMMENT 'The author of the list, lower-case hex.',
  url        Nullable(String) COMMENT 'A relay that the list declares for writes, in the canonical form of the URL rules; NULL on the one row that stands for the list itself.',
  relay      Nullable(String) COMMENT 'The canonical relay of the URL (relay map); the URL itself when the registry does not have it.',
  t_from     UInt64           COMMENT 'created_at of the list, Unix seconds: it holds from here.',
  t_to       Nullable(UInt64) COMMENT 'created_at of the next list of the author, excluded; NULL: none is stored.',
  list_id    String           COMMENT 'Event id of the kind 10002, lower-case hex.',
  insert_day Date             COMMENT 'The UTC day that list entered.',
  tags_known Bool             COMMENT 'false: the list is stored at level meta, so its relays are not known.',
  as_of      Nullable(Date)   COMMENT 'The last insert day in the table, UTC.'
) AS
SELECT lower(hex(w.pubkey)) AS pubkey, nullIf(w.url, '') AS url, nullIf(if(r.relay = '', w.url, r.relay), '') AS relay,
       w.t_from AS t_from, nullIf(w.t_to, 18446744073709551615) AS t_to, lower(hex(w.list)) AS list_id,
       toDate(w.ins) AS insert_day, toBool(w.tags_known) AS tags_known,
       (SELECT toDate(nullIf(max(done_ins), 0)) FROM bigbrotr.derived_state FINAL WHERE tbl = 'write_relay_span')
         AS as_of
FROM (SELECT DISTINCT pubkey, url, t_from, t_to, list, ins, tags_known   -- a list can name a relay with write and with no marker
      FROM bigbrotr.write_relay_span FINAL WHERE marker IN ('', 'write')) AS w
LEFT JOIN (SELECT a.url AS url, any(c.url) AS relay
           FROM bigbrotr.relays AS a
           INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS c
                   ON c.id = dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(a.id), a.id)
           GROUP BY a.url) AS r ON r.url = w.url
SETTINGS join_use_nulls = 0
COMMENT 'Which relays each author declared for writes (NIP-65), from when to when: one row per relay of each stored kind 10002, and one for the list.';

CREATE OR REPLACE VIEW bb.follow_span (
  followed   Nullable(String) COMMENT 'The followed key, lower-case hex; NULL: the row of a list itself, one per list, also of an empty one.',
  follower   String           COMMENT 'The author of the lists, lower-case hex.',
  t_from     UInt64           COMMENT 'created_at of the first list of the span, Unix seconds.',
  t_to       Nullable(UInt64) COMMENT 'created_at of the first list after it that does not name the key; NULL: the newest list names it.',
  list_id    String           COMMENT 'Id of the first list of the span, a kind 3 event, lower-case hex.',
  insert_day Date             COMMENT 'The UTC day that list entered.',
  tags_known Bool             COMMENT 'false: the list is stored at meta, so its follows are not known.',
  as_of      Nullable(Date)   COMMENT 'The last insert day in the table, UTC.'
) AS
SELECT nullIf(lower(hex(t.target)), repeat('0', 64)) AS followed, lower(hex(t.author)) AS follower,
       t.t_from AS t_from, nullIf(t.t_to, 18446744073709551615) AS t_to, lower(hex(t.list)) AS list_id,
       toDate(t.ins) AS insert_day, toBool(t.tags_known) AS tags_known,
       (SELECT toDate(nullIf(max(done_ins), 0)) FROM bigbrotr.derived_state FINAL WHERE tbl = 'list_span') AS as_of
FROM bigbrotr.list_span AS t FINAL
WHERE t.kind = 3
COMMENT 'Which author followed which key, from when to when: one row per unbroken run of lists that name the key. Only the lists that this installation holds: the follows before a list that it missed or removed hold longer here. A row with t_to = t_from never held.';

CREATE OR REPLACE VIEW bb.mutes (
  muted String         COMMENT 'The muted key, lower-case hex.',
  muter String         COMMENT 'The author of the mute list, lower-case hex.',
  as_of Nullable(Date) COMMENT 'The last insert day in the table, UTC.'
) AS
SELECT lower(hex(t.target)) AS muted, lower(hex(t.author)) AS muter,
       (SELECT toDate(nullIf(max(done_ins), 0)) FROM bigbrotr.derived_state FINAL WHERE tbl = 'list_span') AS as_of
FROM bigbrotr.list_span AS t FINAL
WHERE t.kind = 10000 AND t.t_to = 18446744073709551615 AND t.target != toFixedString('', 32)
COMMENT 'The keys that the current public mute list of an author names (kind 10000). The encrypted part of a list is never read.';

CREATE OR REPLACE VIEW bb.author_counts (
  pubkey           String           COMMENT 'The key, lower-case hex.',
  notes            UInt64           COMMENT 'Kind 1 events of the key, the replies too.',
  replies          UInt64           COMMENT 'Of them, the replies: an e tag whose marker is not mention.',
  reactions_recd   UInt64           COMMENT 'Kind 7 events of other authors whose last p tag is the key.',
  reports_recd     UInt64           COMMENT 'Kind 1984 events of other authors that name the key.',
  reports_sent     UInt64           COMMENT 'Kind 1984 events of the key.',
  first_created_at Nullable(UInt64) COMMENT 'Smallest created_at of the events of the key, those of kind 445 and of the restricted kinds left out; NULL when none is stored.',
  as_of            Nullable(Date)   COMMENT 'The last insert day in the counts, UTC.'
) AS
WITH (SELECT max(done_ins) FROM bigbrotr.derived_state FINAL WHERE tbl = 'author_counts') AS done
SELECT lower(hex(t.pubkey)) AS pubkey, sum(t.posts + t.replies) AS notes, sum(t.replies) AS replies,
       sum(t.reactions_recd) AS reactions_recd, sum(t.reports_recd) AS reports_recd,
       sum(t.reports_sent) AS reports_sent, nullIf(min(t.first_ca), 18446744073709551615) AS first_created_at,
       toDate(nullIf(done, 0)) AS as_of
FROM bigbrotr.author_counts AS t FINAL
WHERE t.ins <= done
GROUP BY t.pubkey
COMMENT 'What the record counts for each key: its notes and replies, the reactions and reports of others, its reports. A kind stored at meta counts only in first_created_at. A removed month leaves it at the next rebuild.';

CREATE OR REPLACE VIEW bb.rank_runs (
  run         UInt32           COMMENT 'Number of the run; a larger one is newer.',
  as_of       Nullable(Date)   COMMENT 'The cut of the graph: the last insert day in it, UTC.',
  started     DateTime64(3)    COMMENT 'Start of the computation, UTC milliseconds.',
  ended       DateTime64(3)    COMMENT 'End of the computation, UTC milliseconds.',
  seeds       Array(String)    COMMENT 'The keys that the ranking starts from, lower-case hex, in order.',
  seeds_hash  String           COMMENT 'SHA-256 of the seeds one after the other as bytes, lower-case hex.',
  algorithm   UInt16           COMMENT 'Version of the computation.',
  nodes       UInt32           COMMENT 'Keys in the graph: each key of a follow, and the seeds.',
  listed      UInt32           COMMENT 'Keys with a follow list whose follows are known.',
  dangling    UInt32           COMMENT 'Keys that follow nobody.',
  edges       UInt64           COMMENT 'Follows in the graph.',
  aged_lists  UInt32           COMMENT 'Follow lists older than 365 days at the cut.',
  passes      UInt16           COMMENT 'Passes of the computation.',
  l1          Float64          COMMENT 'Change of the scores in the last pass.',
  converged   Bool             COMMENT 'false: the run stopped at its limit of passes and ranked no key.',
  floor       UInt32           COMMENT 'Keys with a score above 1 / nodes.',
  max_score   Float64          COMMENT 'The largest score.',
  service_key Nullable(String) COMMENT 'NIP-85 service key that publishes the run, lower-case hex; NULL: publication was off.'
) AS
SELECT t.run AS run, toDate(t.as_of) AS as_of, t.started AS started, t.ended AS ended,
       arrayMap(s -> lower(hex(s)), t.seeds) AS seeds, lower(hex(t.seeds_hash)) AS seeds_hash,
       t.algorithm AS algorithm, t.nodes AS nodes, t.listed AS listed, t.dangling AS dangling, t.edges AS edges,
       t.aged_lists AS aged_lists, t.passes AS passes, t.l1 AS l1, toBool(t.converged) AS converged,
       t.floor AS floor, t.max_score AS max_score, nullIf(lower(hex(t.service_key)), repeat('0', 64)) AS service_key
FROM bigbrotr.rank_runs AS t FINAL
COMMENT 'Every computation of the ranking, with its seeds, its cut and its graph, also those that did not converge. A rank is an opinion of its seeds: cite both with it.';

CREATE OR REPLACE VIEW bb.rank (
  pubkey           String           COMMENT 'The key, lower-case hex.',
  position         UInt32           COMMENT 'Place of the key by its score, from 1; equal scores by key.',
  rank             UInt8            COMMENT 'The scaled rank: 100 the closest key to the seeds, 0 no closer than a key picked at random.',
  score            Float64          COMMENT 'Score of the key; the scores of a run sum to 1.',
  followers        UInt32           COMMENT 'Followers of the key in the graph of the run.',
  notes            UInt64           COMMENT 'The next six are those of bb.author_counts at the cut: kind 1 events of the key, the replies too.',
  replies          UInt64           COMMENT 'Of them, the replies.',
  reactions_recd   UInt64           COMMENT 'Kind 7 events of other authors whose last p tag is the key.',
  reports_recd     UInt64           COMMENT 'Kind 1984 events of other authors that name the key.',
  reports_sent     UInt64           COMMENT 'Kind 1984 events of the key.',
  first_created_at Nullable(UInt64) COMMENT 'Smallest created_at of the events of the key, those of the restricted kinds and of the kinds that one-time keys sign left out; NULL when no other is stored.',
  run              UInt32           COMMENT 'The run, and with the columns after it what bb.rank_runs says of it.',
  as_of            Nullable(Date)   COMMENT 'The cut of the graph and of the counts: the last insert day in them, UTC.',
  started          DateTime64(3)    COMMENT 'Start of the computation, UTC milliseconds.',
  ended            DateTime64(3)    COMMENT 'End of the computation, UTC milliseconds.',
  seeds            Array(String)    COMMENT 'The keys whose opinion the rank is, lower-case hex, in order.',
  seeds_hash       String           COMMENT 'SHA-256 of the seeds one after the other as bytes, lower-case hex.',
  algorithm        UInt16           COMMENT 'Version of the computation.',
  nodes            UInt32           COMMENT 'Keys in the graph.',
  listed           UInt32           COMMENT 'Keys with a follow list whose follows are known.',
  dangling         UInt32           COMMENT 'Keys that follow nobody.',
  edges            UInt64           COMMENT 'Follows in the graph.',
  aged_lists       UInt32           COMMENT 'Follow lists older than 365 days at the cut.',
  passes           UInt16           COMMENT 'Passes of the computation.',
  l1               Float64          COMMENT 'Change of the scores in the last pass.',
  converged        Bool             COMMENT 'true: a run that did not converge ranks no key.',
  floor            UInt32           COMMENT 'Keys with a score above 1 / nodes.',
  max_score        Float64          COMMENT 'The largest score.',
  service_key      Nullable(String) COMMENT 'NIP-85 service key that publishes the run, lower-case hex; NULL: publication was off.'
) AS
SELECT lower(hex(k.pubkey)) AS pubkey, k.position AS position, k.rank AS rank, k.score AS score,
       k.followers AS followers, k.posts + k.replies AS notes, k.replies AS replies,
       k.reactions_recd AS reactions_recd, k.reports_recd AS reports_recd, k.reports_sent AS reports_sent,
       nullIf(k.first_ca, 18446744073709551615) AS first_created_at,
       r.run AS run, r.as_of AS as_of, r.started AS started, r.ended AS ended, r.seeds AS seeds,
       r.seeds_hash AS seeds_hash, r.algorithm AS algorithm, r.nodes AS nodes, r.listed AS listed,
       r.dangling AS dangling, r.edges AS edges, r.aged_lists AS aged_lists, r.passes AS passes, r.l1 AS l1,
       r.converged AS converged, r.floor AS floor, r.max_score AS max_score, r.service_key AS service_key
FROM bigbrotr.rank AS k
INNER JOIN bb.rank_runs AS r ON r.run = k.run
-- the number alone, so that the read opens the one partition of the run; of a run whose keys are here
WHERE k.run = (SELECT max(run) FROM bigbrotr.rank
               WHERE run IN (SELECT run FROM bigbrotr.rank_runs FINAL WHERE converged = 1))
COMMENT 'The keys of the newest run of the ranking that converged, from the point of view of its seeds. Every run: bb.rank_runs.';

-- v0.10: the zap receipts.

-- Lookup views: parametric, each hits a key. The id, author and value parameters are hex.

-- Not a view of bb: the row of one event by its id, with its coordinate, for bb.event_by_id and for the core, which has
-- the marks of an event by reads of its own: the engine plans the reads of the marks in the view for them also when a
-- statement asks for no mark.
CREATE OR REPLACE VIEW event_found AS
WITH
  -- the id_index rows of the 8-byte prefix: prefixes collide, so up to 8 events (a 64-bit multi-collision of 9 ids)
  (SELECT groupArray((kind, created_at, pk4)) FROM (
     SELECT DISTINCT kind, created_at, pk4 FROM bigbrotr.id_index WHERE id8 = substring(unhex({id:String}), 1, 8)
     LIMIT 8)) AS l
SELECT e.*, if(kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999,
                concat(toString(kind), ':', lower(hex(pubkey)), ':',
                       if(kind >= 30000, arrayFirst(t -> t[1] = 'd', tags)[2], '')), '') AS coordinate
FROM bigbrotr.events AS e FINAL
-- the events key range of each row, as in bb.feed: kind and created_at from the tuple in has(l, ...), the pubkey
-- prefix from startsWith, one term per row; PREWHERE, for with FINAL the engine reads every column of the granule else
PREWHERE (startsWith(e.pubkey, l[1].3) OR startsWith(e.pubkey, l[2].3) OR startsWith(e.pubkey, l[3].3) OR startsWith(e.pubkey, l[4].3)
       OR startsWith(e.pubkey, l[5].3) OR startsWith(e.pubkey, l[6].3) OR startsWith(e.pubkey, l[7].3) OR startsWith(e.pubkey, l[8].3))
  AND has(l, (e.kind, e.created_at, substring(e.pubkey, 1, 4)))
  AND e.id = unhex({id:String})
SETTINGS do_not_merge_across_partitions_select_final = 1;

CREATE OR REPLACE VIEW bb.event_by_id (
  id          String                                       COMMENT 'Event id, lower-case hex.',
  pubkey      String                                       COMMENT 'Public key of the author, lower-case hex.',
  kind        UInt16                                       COMMENT 'Event kind.',
  created_at  UInt64                                       COMMENT 'The time the author wrote, Unix seconds, as signed.',
  tags        Array(Array(String))                         COMMENT 'The tags; at level meta only the first d of an addressable kind and the first expiration.',
  content     Nullable(String)                             COMMENT 'The content; NULL unless level = full.',
  sig         Nullable(String)                             COMMENT 'Signature, lower-case hex; NULL at level meta.',
  level       Enum8('meta' = 10, 'lean' = 20, 'full' = 30) COMMENT 'Storage level.',
  received_bytes UInt32                                     COMMENT 'Bytes of content as received, at every level.',
  insert_day  Date                                         COMMENT 'The UTC day the first body row of this id at its level entered.',
  deletion_requested Nullable(Bool)                        COMMENT 'The author asked to delete it (NIP-09), by a request in the record now; NULL when none is found before the first closed day of deletion in bb.derived_state.',
  expired     Bool                                         COMMENT 'Its expiration tag (NIP-40) is in the past now.',
  vanish_requested Nullable(Bool)                          COMMENT 'The author asked every relay to vanish (NIP-62, ALL_RELAYS) at or after created_at; NULL as in deletion_requested.'
) AS
WITH
  (SELECT max(done_ins) > 0 FROM bigbrotr.derived_state FINAL WHERE tbl = 'deletion') AS asked,
  page AS (SELECT * FROM bigbrotr.event_found(id = {id:String})),
  -- the requests in the record now that name a row of the page: a kind 5 of its author through tags, a kind 62 by the key
  live AS (
    SELECT t[1] AS tk, if(tk = 'e', unhex(t[2]), t[2]) AS target, substring(pubkey, 1, 32) AS author, '' AS scope,
           created_at AS del_ca
    FROM bigbrotr.events ARRAY JOIN tags AS t
    WHERE kind = 5 AND pubkey IN (SELECT pubkey FROM page) AND t[1] IN ('e', 'a')
      AND t[2] IN (SELECT arrayJoin([lower(hex(id)), coordinate]) FROM page) AND t[2] != ''
      AND created_at IN (
        SELECT created_at FROM bigbrotr.tags
        WHERE name IN ('e', 'a') AND kind = 5 AND pk4 IN (SELECT substring(pubkey, 1, 4) FROM page)
          AND value IN (SELECT arrayJoin([lower(hex(id)), coordinate]) FROM page))
    UNION ALL
    SELECT 'v', substring(pubkey, 1, 32), substring(pubkey, 1, 32), '', created_at FROM bigbrotr.events
    WHERE kind = 62 AND pubkey IN (SELECT pubkey FROM page)
      AND arrayExists(t -> t[1] = 'relay' AND t[2] = 'ALL_RELAYS', tags)),
  -- these and the ones that the job has read: its id, its coordinate or its author, as in bb.event
  requests AS (
    SELECT p.id AS id, d.tk AS tk
    FROM (SELECT id, pubkey, created_at,
                 arrayJoin([(if(kind = 5, '', 'e'), substring(id, 1, 32)), ('a', coordinate), ('v', substring(pubkey, 1, 32))]) AS key
          FROM page) AS p
    INNER JOIN (SELECT toString(tk) AS tk, target, substring(author, 1, 32) AS author, scope, del_ca
                FROM bigbrotr.deletion
                WHERE target != '' AND target IN (
                  SELECT arrayJoin([substring(id, 1, 32), coordinate, substring(pubkey, 1, 32)]) FROM page)
                UNION ALL SELECT * FROM live) AS d
            ON d.tk = p.key.1 AND d.target = p.key.2 AND d.author = substring(p.pubkey, 1, 32)
    WHERE d.tk = 'e' OR d.del_ca >= p.created_at AND d.scope = '')
SELECT lower(hex(e.id)) AS id, lower(hex(e.pubkey)) AS pubkey, e.kind AS kind, e.created_at AS created_at,
       e.tags AS tags, if(e.level = 'full', e.content, NULL) AS content,
       if(e.level = 'meta', NULL, lower(hex(e.sig))) AS sig, e.level AS level, e.content_len AS received_bytes,
       toDate(e.ins) AS insert_day,
       toBool(if(e.id IN (SELECT id FROM requests WHERE tk != 'v'), true, if(asked, false, NULL))) AS deletion_requested,
       toBool(match(arrayFirst(t -> t[1] = 'expiration', e.tags)[2] AS expiration, '^0*[1-9][0-9]{0,18}$')
              AND toUInt64OrZero(expiration) <= toUnixTimestamp(now())) AS expired,
       toBool(if(e.id IN (SELECT id FROM requests WHERE tk = 'v'), true, if(asked, false, NULL))) AS vanish_requested
FROM page AS e
SETTINGS do_not_merge_across_partitions_select_final = 1
COMMENT 'The event {id}, as bb.event: through id_index, then the events key. No row: not stored, or its insert day is not indexed yet.';

-- Not a view of bb: what each reading got through, [t_from, t_to) of created_at, for the kinds that it asked. A removed
-- month cuts a reading in pieces. What a reading proves is one rule, here and in event_presence: the last row of a reading
-- got furthest; it says of the kinds that it asked what the relay had when it began, so nothing of the seconds after that;
-- and nothing when its day has provenance `off`, or when an operator removed the month after it began. A removal by kind,
-- author or id takes some events of a stretch and not the stretch: only event_presence reads it. One by `level` takes no
-- event. The seconds of `unread` are in no piece's proof: it holds more events of them than it was given.
CREATE OR REPLACE VIEW read_pieces AS
WITH
  -- the removed months, sorted, each with the end of its last removal: [0, 2020-01-01) for 0, [2040-01-01, 2^64) for 1
  (SELECT arraySort(groupArray((multiIf(m = 0, toUInt64(0), m = 1, toUInt64(2208988800), toUInt64(toUInt16(first)) * 86400),
                                multiIf(m = 0, toUInt64(1577836800), m = 1, toUInt64(18446744073709551615),
                                        toUInt64(toUInt16(addMonths(first, 1))) * 86400), ended)))
   FROM (SELECT arrayJoin(JSONExtract(arg, 'Array(UInt32)')) AS m, makeDate(intDiv(m, 100), m % 100, 1) AS first,
                max(if(state = 'running', toDateTime64('2299-12-31 00:00:00', 3, 'UTC'), updated)) AS ended
         FROM bigbrotr.prune_log FINAL
         WHERE what IN ('months', 'provenance', 'keep') GROUP BY m)) AS removed
SELECT relay, started_at, method, access, kinds, piece.1 AS t_from, piece.2 AS t_to, unread
FROM (SELECT relay, started_at, method, access, kinds, unread, reached AS a,
             least(t_to, toUInt64(toUnixTimestamp(started_at)) + 1) AS b,
             arrayFilter(x -> x.3 >= started_at AND x.2 > a AND x.1 < b, removed) AS cuts
      FROM bigbrotr.readings FINAL
      WHERE method != 'live' AND a < b AND insert_day NOT IN (SELECT off FROM bigbrotr.off_days))
ARRAY JOIN arrayZip(arrayPushFront(cuts.2, a), arrayPushBack(cuts.1, b)) AS piece
WHERE piece.1 < piece.2;

CREATE OR REPLACE VIEW bb.coverage (
  t_from   UInt64 COMMENT 'Start of a stretch of created_at that was read, included, Unix seconds.',
  t_to     UInt64 COMMENT 'Its end, excluded.',
  kinds    Array(Tuple(first UInt16, last UInt16)) COMMENT 'The kinds that were asked, as runs (first, last), both included. Readings that asked other kinds have stretches of their own.',
  readings UInt64 COMMENT 'The readings that make up the stretch.'
) AS
WITH
  pieces AS (SELECT relay, started_at, kinds AS asked, t_from AS a, t_to AS b
             FROM bigbrotr.read_pieces
             WHERE relay IN (SELECT id FROM bigbrotr.relay_names
                             WHERE relay IN (SELECT relay FROM bigbrotr.relay_names WHERE url = {relay:String}))
               AND toString(method) = {method:String} AND toString(access) = {access:String}),
  -- a piece that starts after every earlier end starts a new stretch
  ordered AS (SELECT *, max(b) OVER (PARTITION BY asked ORDER BY a, b ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) AS reach
              FROM pieces)
SELECT min(a) AS t_from, max(b) AS t_to, CAST(asked, 'Array(Tuple(first UInt16, last UInt16))') AS kinds, uniqExact(relay, started_at) AS readings
FROM (SELECT *, countIf(a > reach) OVER (PARTITION BY asked ORDER BY a, b ROWS UNBOUNDED PRECEDING) AS stretch FROM ordered)
GROUP BY asked, stretch
COMMENT 'The stretches of created_at that readings of the relay {relay} got through, by method, access and the kinds that they asked. An event of such a time and kind that bb.presence_change does not name was not there when it was read, but for one that the relay announced and did not serve (unserved of bb.reading). A month that an operator removed counts again from the next reading on.';

CREATE OR REPLACE VIEW bb.presence_changes_of (
  id         String           COMMENT 'Event id, lower-case hex.',
  relay      String           COMMENT 'The canonical relay (relay map).',
  url        String           COMMENT 'The address that was read. Each address of a relay has changes of its own.',
  seq        UInt16           COMMENT '0: the event appeared at the address; each change after it adds one.',
  change     Enum8('appeared' = 0, 'vanished' = 1) COMMENT 'What changed.',
  method     String           COMMENT 'live, req, neg (announced, not served) or import.',
  access     String           COMMENT 'anon or auth.',
  import_id  Nullable(UInt16) COMMENT 'The import that brought the row; NULL for what this installation noticed.',
  noticed_at DateTime64(3)    COMMENT 'When it was noticed first, UTC milliseconds.',
  delay_ms   Nullable(Int64)  COMMENT 'noticed_at - created_at in milliseconds, for an event that first came live here; else NULL.'
) AS
WITH loc AS (SELECT created_at FROM bigbrotr.id_index
             WHERE id8 = substring(unhex({id:String}), 1, 8))   -- every id8 match: prefixes collide
SELECT lower({id:String}) AS id, r.relay AS relay, r.url AS url, g.seq AS seq,
       CAST(toInt8(g.seq % 2), 'Enum8(\'appeared\' = 0, \'vanished\' = 1)') AS change,
       toString(g.method) AS method, toString(g.access) AS access, nullIf(g.import_id, 0) AS import_id,
       CAST(g.noticed_at AS DateTime64(3)) AS noticed_at,
       -- a created_at from year 10000 on has no delay that fits: NULL
       if(g.method = 'live' AND g.seq = 0 AND g.created_at < 253402300800,
          toUnixTimestamp64Milli(g.noticed_at) - toInt64(g.created_at) * 1000, NULL) AS delay_ms
FROM (SELECT p.relay AS address, p.seq AS seq, p.method AS method, p.access AS access, p.import_id AS import_id,
             any(p.created_at) AS created_at, min(p.noticed_at) AS noticed_at
      FROM bigbrotr.presence_changes AS p
      WHERE p.created_at IN (SELECT created_at FROM loc) AND p.id = unhex({id:String})
      GROUP BY p.relay, p.seq, p.method, p.access, p.import_id) AS g
INNER JOIN bigbrotr.relay_names AS r ON r.id = g.address
COMMENT 'Where the event {id} appeared, and where it vanished, address by address. No row when provenance was off: config_log tells not recorded from no relay.';

CREATE OR REPLACE VIEW bb.events_of (
  id          String                                       COMMENT 'Event id, lower-case hex.',
  pubkey      String                                       COMMENT 'Public key of the author, lower-case hex.',
  kind        UInt16                                       COMMENT 'Event kind.',
  created_at  UInt64                                       COMMENT 'The time the author wrote, Unix seconds, as signed.',
  tags        Array(Array(String))                         COMMENT 'The tags; at level meta only the first d of an addressable kind and the first expiration.',
  content     Nullable(String)                             COMMENT 'The content; NULL unless level = full.',
  sig         Nullable(String)                             COMMENT 'Signature, lower-case hex; NULL at level meta.',
  level       Enum8('meta' = 10, 'lean' = 20, 'full' = 30) COMMENT 'Storage level.',
  received_bytes UInt32                                     COMMENT 'Bytes of content as received, at every level.',
  insert_day  Date                                         COMMENT 'The UTC day the first body row of this id at its level entered.',
  deletion_requested Nullable(Bool)                        COMMENT 'The author asked to delete it (NIP-09), by a request that entered up to as_of of deletion in bb.derived_state; NULL before the first such day.',
  expired     Bool                                         COMMENT 'Its expiration tag (NIP-40) is in the past now.',
  vanish_requested Nullable(Bool)                          COMMENT 'The author asked every relay to vanish (NIP-62, ALL_RELAYS) at or after created_at; NULL as in deletion_requested.'
) AS
WITH
  (SELECT max(done_ins) > 0 FROM bigbrotr.derived_state FINAL WHERE tbl = 'deletion') AS asked,
  page AS (
    SELECT e.*, if(kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999,
                    concat(toString(kind), ':', lower(hex(pubkey)), ':',
                           if(kind >= 30000, arrayFirst(t -> t[1] = 'd', tags)[2], '')), '') AS coordinate
    FROM bigbrotr.events AS e FINAL
    WHERE e.pubkey = unhex({author:String})
      AND (has({kinds:Array(UInt16)}, e.kind)                     -- the events key, per kind
           OR (empty({kinds:Array(UInt16)})                       -- every kind: through by_author
               AND (e.kind, e.created_at) IN (SELECT kind, created_at FROM bigbrotr.by_author
                                              WHERE pk8 = substring(unhex({author:String}), 1, 8))))),
  -- the requests that name a row of the page: its id, its coordinate or its author, as in bb.event
  requests AS (
    SELECT p.id AS id, d.tk AS tk
    FROM (SELECT id, pubkey, created_at,
                 arrayJoin([(if(kind = 5, '', 'e'), substring(id, 1, 32)), ('a', coordinate), ('v', substring(pubkey, 1, 32))]) AS key
          FROM page) AS p
    INNER JOIN (SELECT tk, target, author, scope, del_ca FROM bigbrotr.deletion
                WHERE target != '' AND target IN (
                  SELECT arrayJoin([substring(id, 1, 32), coordinate, substring(pubkey, 1, 32)]) FROM page)) AS d
            ON toString(d.tk) = p.key.1 AND d.target = p.key.2 AND d.author = p.pubkey
    WHERE d.tk = 'e' OR d.del_ca >= p.created_at AND d.scope = '')
SELECT lower(hex(e.id)) AS id, lower(hex(e.pubkey)) AS pubkey, e.kind AS kind, e.created_at AS created_at,
       e.tags AS tags, if(e.level = 'full', e.content, NULL) AS content,
       if(e.level = 'meta', NULL, lower(hex(e.sig))) AS sig, e.level AS level, e.content_len AS received_bytes,
       toDate(e.ins) AS insert_day,
       toBool(if(asked, e.id IN (SELECT id FROM requests WHERE tk != 'v'), NULL)) AS deletion_requested,
       toBool(match(arrayFirst(t -> t[1] = 'expiration', e.tags)[2] AS expiration, '^0*[1-9][0-9]{0,18}$')
              AND toUInt64OrZero(expiration) <= toUnixTimestamp(now())) AS expired,
       toBool(if(asked, e.id IN (SELECT id FROM requests WHERE tk = 'v'), NULL)) AS vanish_requested
FROM page AS e
ORDER BY created_at DESC, id
SETTINGS do_not_merge_across_partitions_select_final = 1
COMMENT 'The events of {author} of the kinds {kinds}, newest first, as bb.event; kinds = [] gives every kind, through by_author.';

CREATE OR REPLACE VIEW bb.feed (
  id          String                                       COMMENT 'Event id, lower-case hex.',
  pubkey      String                                       COMMENT 'Public key of the author, lower-case hex.',
  kind        UInt16                                       COMMENT 'Event kind.',
  created_at  UInt64                                       COMMENT 'The time the author wrote, Unix seconds, as signed.',
  tags        Array(Array(String))                         COMMENT 'The tags; at level meta only the first d of an addressable kind and the first expiration.',
  content     Nullable(String)                             COMMENT 'The content; NULL unless level = full.',
  sig         Nullable(String)                             COMMENT 'Signature, lower-case hex; NULL at level meta.',
  level       Enum8('meta' = 10, 'lean' = 20, 'full' = 30) COMMENT 'Storage level.',
  received_bytes UInt32                                     COMMENT 'Bytes of content as received, at every level.',
  insert_day  Date                                         COMMENT 'The UTC day the first body row of this id at its level entered.',
  deletion_requested Nullable(Bool)                        COMMENT 'The author asked to delete it (NIP-09), by a request that entered up to as_of of deletion in bb.derived_state; NULL before the first such day.',
  expired     Bool                                         COMMENT 'Its expiration tag (NIP-40) is in the past now.',
  vanish_requested Nullable(Bool)                          COMMENT 'The author asked every relay to vanish (NIP-62, ALL_RELAYS) at or after created_at; NULL as in deletion_requested.'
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
            optimize_read_in_order = 1, query_plan_read_in_order = 1, query_plan_enable_optimizations = 1) AS n,
  (SELECT max(done_ins) > 0 FROM bigbrotr.derived_state FINAL WHERE tbl = 'deletion') AS asked,
  page AS (
    SELECT e.*, if(kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999,
                    concat(toString(kind), ':', lower(hex(pubkey)), ':',
                           if(kind >= 30000, arrayFirst(t -> t[1] = 'd', tags)[2], '')), '') AS coordinate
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
      AND has(n, (e.created_at, substring(e.id, 1, 8), substring(e.pubkey, 1, 4)))),
  -- the requests that name a row of the page: its id, its coordinate or its author, as in bb.event
  requests AS (
    SELECT p.id AS id, d.tk AS tk
    FROM (SELECT id, pubkey, created_at,
                 arrayJoin([(if(kind = 5, '', 'e'), substring(id, 1, 32)), ('a', coordinate), ('v', substring(pubkey, 1, 32))]) AS key
          FROM page) AS p
    INNER JOIN (SELECT tk, target, author, scope, del_ca FROM bigbrotr.deletion
                WHERE target != '' AND target IN (
                  SELECT arrayJoin([substring(id, 1, 32), coordinate, substring(pubkey, 1, 32)]) FROM page)) AS d
            ON toString(d.tk) = p.key.1 AND d.target = p.key.2 AND d.author = p.pubkey
    WHERE d.tk = 'e' OR d.del_ca >= p.created_at AND d.scope = '')
SELECT lower(hex(e.id)) AS id, lower(hex(e.pubkey)) AS pubkey, e.kind AS kind, e.created_at AS created_at,
       e.tags AS tags, if(e.level = 'full', e.content, NULL) AS content,
       if(e.level = 'meta', NULL, lower(hex(e.sig))) AS sig, e.level AS level, e.content_len AS received_bytes,
       toDate(e.ins) AS insert_day,
       toBool(if(asked, e.id IN (SELECT id FROM requests WHERE tk != 'v'), NULL)) AS deletion_requested,
       toBool(match(arrayFirst(t -> t[1] = 'expiration', e.tags)[2] AS expiration, '^0*[1-9][0-9]{0,18}$')
              AND toUInt64OrZero(expiration) <= toUnixTimestamp(now())) AS expired,
       toBool(if(asked, e.id IN (SELECT id FROM requests WHERE tk = 'v'), NULL)) AS vanish_requested
FROM page AS e
ORDER BY created_at DESC, id
SETTINGS do_not_merge_across_partitions_select_final = 1
COMMENT 'The newest 100 events of kind {kind}, newest first, as bb.event: the newest 100 rows of by_time, each read on its own events key range. Older events of a kind: bb.event with the kind and a created_at range.';

CREATE OR REPLACE VIEW bb.tagged (
  id         String COMMENT 'Event id, lower-case hex.',
  kind       UInt16 COMMENT 'Event kind.',
  pubkey     String COMMENT 'Public key of the author, lower-case hex.',
  created_at UInt64 COMMENT 'The time the author wrote, Unix seconds, as signed.'
) AS
WITH
  -- the pubkey prefixes of the tag rows, 101 at most: more than 100 authors have no key range each
  (SELECT groupArray(pk4) FROM (
     SELECT DISTINCT pk4 FROM bigbrotr.tags WHERE name = {name:String} AND value = {value:String} LIMIT 101)) AS a
SELECT lower(hex(e.id)) AS id, e.kind AS kind, lower(hex(e.pubkey)) AS pubkey, e.created_at AS created_at
FROM bigbrotr.events AS e FINAL
-- The events key range of each author, as in bb.feed: kind and created_at from the tuple, the pubkey prefix from
-- startsWith. A tag of more than 100 authors reads every event of the kinds and months of its rows.
WHERE (length(a) > 100
       OR startsWith(e.pubkey, a[1]) OR startsWith(e.pubkey, a[2]) OR startsWith(e.pubkey, a[3]) OR startsWith(e.pubkey, a[4])
       OR startsWith(e.pubkey, a[5]) OR startsWith(e.pubkey, a[6]) OR startsWith(e.pubkey, a[7]) OR startsWith(e.pubkey, a[8])
       OR startsWith(e.pubkey, a[9]) OR startsWith(e.pubkey, a[10]) OR startsWith(e.pubkey, a[11]) OR startsWith(e.pubkey, a[12])
       OR startsWith(e.pubkey, a[13]) OR startsWith(e.pubkey, a[14]) OR startsWith(e.pubkey, a[15]) OR startsWith(e.pubkey, a[16])
       OR startsWith(e.pubkey, a[17]) OR startsWith(e.pubkey, a[18]) OR startsWith(e.pubkey, a[19]) OR startsWith(e.pubkey, a[20])
       OR startsWith(e.pubkey, a[21]) OR startsWith(e.pubkey, a[22]) OR startsWith(e.pubkey, a[23]) OR startsWith(e.pubkey, a[24])
       OR startsWith(e.pubkey, a[25]) OR startsWith(e.pubkey, a[26]) OR startsWith(e.pubkey, a[27]) OR startsWith(e.pubkey, a[28])
       OR startsWith(e.pubkey, a[29]) OR startsWith(e.pubkey, a[30]) OR startsWith(e.pubkey, a[31]) OR startsWith(e.pubkey, a[32])
       OR startsWith(e.pubkey, a[33]) OR startsWith(e.pubkey, a[34]) OR startsWith(e.pubkey, a[35]) OR startsWith(e.pubkey, a[36])
       OR startsWith(e.pubkey, a[37]) OR startsWith(e.pubkey, a[38]) OR startsWith(e.pubkey, a[39]) OR startsWith(e.pubkey, a[40])
       OR startsWith(e.pubkey, a[41]) OR startsWith(e.pubkey, a[42]) OR startsWith(e.pubkey, a[43]) OR startsWith(e.pubkey, a[44])
       OR startsWith(e.pubkey, a[45]) OR startsWith(e.pubkey, a[46]) OR startsWith(e.pubkey, a[47]) OR startsWith(e.pubkey, a[48])
       OR startsWith(e.pubkey, a[49]) OR startsWith(e.pubkey, a[50]) OR startsWith(e.pubkey, a[51]) OR startsWith(e.pubkey, a[52])
       OR startsWith(e.pubkey, a[53]) OR startsWith(e.pubkey, a[54]) OR startsWith(e.pubkey, a[55]) OR startsWith(e.pubkey, a[56])
       OR startsWith(e.pubkey, a[57]) OR startsWith(e.pubkey, a[58]) OR startsWith(e.pubkey, a[59]) OR startsWith(e.pubkey, a[60])
       OR startsWith(e.pubkey, a[61]) OR startsWith(e.pubkey, a[62]) OR startsWith(e.pubkey, a[63]) OR startsWith(e.pubkey, a[64])
       OR startsWith(e.pubkey, a[65]) OR startsWith(e.pubkey, a[66]) OR startsWith(e.pubkey, a[67]) OR startsWith(e.pubkey, a[68])
       OR startsWith(e.pubkey, a[69]) OR startsWith(e.pubkey, a[70]) OR startsWith(e.pubkey, a[71]) OR startsWith(e.pubkey, a[72])
       OR startsWith(e.pubkey, a[73]) OR startsWith(e.pubkey, a[74]) OR startsWith(e.pubkey, a[75]) OR startsWith(e.pubkey, a[76])
       OR startsWith(e.pubkey, a[77]) OR startsWith(e.pubkey, a[78]) OR startsWith(e.pubkey, a[79]) OR startsWith(e.pubkey, a[80])
       OR startsWith(e.pubkey, a[81]) OR startsWith(e.pubkey, a[82]) OR startsWith(e.pubkey, a[83]) OR startsWith(e.pubkey, a[84])
       OR startsWith(e.pubkey, a[85]) OR startsWith(e.pubkey, a[86]) OR startsWith(e.pubkey, a[87]) OR startsWith(e.pubkey, a[88])
       OR startsWith(e.pubkey, a[89]) OR startsWith(e.pubkey, a[90]) OR startsWith(e.pubkey, a[91]) OR startsWith(e.pubkey, a[92])
       OR startsWith(e.pubkey, a[93]) OR startsWith(e.pubkey, a[94]) OR startsWith(e.pubkey, a[95]) OR startsWith(e.pubkey, a[96])
       OR startsWith(e.pubkey, a[97]) OR startsWith(e.pubkey, a[98]) OR startsWith(e.pubkey, a[99]) OR startsWith(e.pubkey, a[100]))
  AND (e.kind, e.created_at, substring(e.pubkey, 1, 4), substring(e.id, 1, 4)) IN
      (SELECT kind, created_at, pk4, id4 FROM bigbrotr.tags WHERE name = {name:String} AND value = {value:String})
  -- a prefix only narrows: the tags of the event decide
  AND arrayExists(t -> t[1] = {name:String} AND t[2] = {value:String}, e.tags)
SETTINGS do_not_merge_across_partitions_select_final = 1
COMMENT 'The events with the single-letter tag {name} = {value}, through the tags locator. A tag of more than 100 authors is slow: it reads the kinds and months of its events. An event at level meta keeps only d, and only of an addressable kind.';

-- Not views of bb: the lists of a kind at a cut (docs/spec/statistics.md#rank), in one place for every reader: the graph
-- of the follows ({kind} = 3) and the public mutes (10000). {cut} is an insert day: only the versions that had entered by
-- its end, and are not dated after it, compete.

-- The list of each author at the cut. known = 0: the version is stored at meta, or no version of the author competes
CREATE OR REPLACE VIEW lists_at AS
SELECT author, win.1 AS list, win.2 AS t_from, win.3 AS t_to, win.4 AS known
FROM (SELECT author, argMaxIf((list, t_from, t_to, tags_known), (t_from, bitNot(list)),
                              t_from < (toUInt64({cut:UInt16}) + 1) * 86400 AND ins <= {cut:UInt16}) AS win
      FROM bigbrotr.list_span FINAL
      WHERE kind = {kind:UInt16} AND target = toFixedString('', 32)
      GROUP BY author);

-- The keys that these lists name. Only an author with a version that came after the cut or is dated after it has another
-- list at the cut than now: these authors are few, so the join holds few keys and the read of the others is one pass
CREATE OR REPLACE VIEW named_at AS
SELECT f.target AS target, f.author AS author
FROM (SELECT target, author, t_from, t_to, list FROM bigbrotr.list_span FINAL
      WHERE kind = {kind:UInt16} AND target != toFixedString('', 32)) AS f
LEFT JOIN (
  SELECT author, list, t_from, t_to, known, 1 AS hit
  FROM bigbrotr.lists_at(kind = {kind:UInt16}, cut = {cut:UInt16})
  WHERE author IN (SELECT author FROM bigbrotr.list_span
                   WHERE kind = {kind:UInt16} AND target = toFixedString('', 32)
                     AND (t_from >= (toUInt64({cut:UInt16}) + 1) * 86400 OR ins > {cut:UInt16}))
) AS w ON w.author = f.author
-- the span that the list is in; a version that lost at its created_at has rows of its own
WHERE if(w.hit = 0, f.t_to = 18446744073709551615,
         w.known = 1 AND if(w.t_to > w.t_from, f.t_from <= w.t_from AND w.t_from < f.t_to, f.list = w.list));

-- Not a view of bb: the presence rule for one event at {at}, for one canonical relay or, with relay = '', for every relay
-- that collect read up to then and every other one that an import names. What the record saw last holds, over the addresses
-- of the relay: a change says that the event is there or vanished; a reading that got to it says that it is still there on an
-- address that had it, and that it is not there on another one. The word of an import counts where this installation
-- noticed no change. With no such thing nobody knows, and `reason` says why.
-- The engine plans a scalar again wherever a nested part uses it, and an argument of a view is a literal, so the event is
-- found once (event_facts) and its facts come as one argument: whether the record knows it, whether its body was removed,
-- created_at, the kind, the author (hex; the first 4 bytes of a removed one), the d tag as its hash and its first 128
-- bytes (hex: the tag can be as long as an event, and a statement cannot; one signer can have millions of tags of one
-- kind, and the first bytes find the row by the key), the expiration and the insert day (0: not known).
CREATE OR REPLACE VIEW event_presence AS
WITH
  {at:DateTime64(3)} AS t,
  unhex({id:String}) AS eid,
  {event:Tuple(UInt8, UInt8, UInt64, UInt16, String, String, UInt64, UInt16)} AS event,
  event.1 AS known, event.2 AS gone, event.3 AS ca, event.4 AS k, event.5 AS author, event.7 AS expires,
  toYYYYMM(toDateTime(least(ca, 4294967295), 'UTC')) AS month,
  -- the actions that removed the event or its copies: how many, the last start day of one that still runs (0: none
  -- runs), the newest, where one that found nothing, so names no table, comes after every other, and the end of the last
  -- one. An id row names the event, so it holds also when no table knows the id any more. A kind row with no month and an
  -- author row end at their start: a body that is here and newer came after them.
  (SELECT (count(), toUInt16(toDate(maxIf(at, state = 'running'), 'UTC')),
           argMax((id, toString(what), toUnixTimestamp64Milli(at)), (notEmpty(tables), id)),
           if(countIf(state = 'running') > 0, toDateTime64('2299-12-31 00:00:00', 3, 'UTC'), max(updated)))
   FROM bigbrotr.prune_log FINAL
   WHERE if(what = 'id', position(arg, concat('"', lower(hex(eid)), '"')) > 0,
            known = 1 AND multiIf(
              what IN ('months', 'provenance', 'keep'),
                has(JSONExtract(arg, 'Array(UInt32)'), multiIf(ca < 1577836800, 0, ca >= 2208988800, 1, month)),
              what = 'kind',
                has(JSONExtract(arg, 'kinds', 'Array(UInt16)'), k)
                  AND if(JSONHas(arg, 'before'), month < JSONExtractUInt(arg, 'before'),
                         gone = 1 OR ca <= toUnixTimestamp(at)),
              what = 'author', startsWith(arg, concat('"', author)) AND (gone = 1 OR ca <= toUnixTimestamp(at)),
              0))) AS removal,
  removal.1 AS removed,
  -- every address of the relay {relay}
  (SELECT groupArray(id) FROM bigbrotr.relays
   WHERE {relay:String} != '' AND dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) IN (
     SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) FROM bigbrotr.relays WHERE url = {relay:String})) AS addr,
  -- the changes up to the instant, each at the first time that it was noticed. An action that is done has deleted all that
  -- it removes, so a row that is still here was written after it; beside one that runs only those written after its day
  -- count.
  changes AS (SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) AS c, relay AS address, seq,
                     import_id, method, access, CAST(min(p.noticed_at) AS DateTime64(3)) AS noticed
              FROM bigbrotr.presence_changes AS p
              WHERE created_at = ca AND id = eid AND known = 1
              GROUP BY relay, seq, import_id, method, access
              HAVING noticed <= t AND min(p.insert_day) > removal.2),
  -- each change once, with the way that says most: one that was served, then one that needs no login; whether it is the
  -- last one of its address by this installation or by one import; and whether its word counts
  steps AS (SELECT c, address, import_id, seq, seq % 2 = 0 AS is_there, min(noticed) AS first, max(noticed) AS changed,
                   argMin((toString(method), toString(access), nullIf(import_id, 0), toUnixTimestamp64Milli(noticed), noticed),
                          (method = 'neg', access, noticed)) AS best,
                   seq = max(seq) OVER (PARTITION BY address, import_id) AS is_last,
                   import_id = 0 OR min(import_id) OVER (PARTITION BY c) > 0 AS counts
            FROM changes GROUP BY c, address, import_id, seq),
  -- of the addresses of a relay the newest that has it, the newest that lost it, and all that have it; and the changes of
  -- the relay, where one of an address that says what another one said before is none
  copy AS (SELECT c, argMaxIf((best, changed), changed, is_last AND counts AND is_there) AS has,
                  argMaxIf((best, changed), changed, is_last AND counts AND NOT is_there) AS lost,
                  groupArrayIf(address, is_last AND is_there AND import_id = 0) AS held,
                  arraySort(groupArrayIf((first, is_there, seq, best.1), import_id = 0)) AS every,
                  arrayFilter((m, i) -> i = 1 OR m.2 != every[i - 1].2, every, arrayEnumerate(every)) AS moves
           FROM steps GROUP BY c),
  -- no reading proves the absence of a restricted kind. With no row in kinds, which no migrate leaves, every kind counts
  -- as one: never an absence that is not proven.
  (SELECT count() = 0 OR countIf(kind = k AND has(marks, 'restricted')) > 0 FROM bigbrotr.kinds) AS restricted,
  -- Why it vanished, by the keys of its facts. An event whose body was removed has no cause.
  gone = 0 AND (k IN (0, 3) OR k BETWEEN 10000 AND 19999 OR k BETWEEN 30000 AND 39999) AS repl,
  tuple(ca, bitNot(toFixedString(substring(eid, 1, 32), 32))) AS version,
  -- the d tag, whole when it is shorter than 128 bytes: a read by it uses the key, one by the hash does not
  unhex(substring(event.6, 33)) AS d_start,
  concat(toString(k), ':', event.5, ':') AS of_author,
  (SELECT max(w) FROM bigbrotr.current
   WHERE repl AND kind = k AND pubkey = unhex(event.5)
     AND startsWith(d, d_start) AND (d = d_start OR length(d_start) = 128)
     AND hex(sipHash128(d)) = substring(event.6, 1, 32)) AS winner,
  -- how many requests to delete it, and to vanish at or after it: from every relay, and from those of a scope
  (SELECT (countIf(tk = 'e' OR tk = 'a' AND del_ca >= ca), countIf(tk = 'v' AND scope = '' AND del_ca >= ca),
           countIf(tk = 'v' AND scope NOT IN ('', 'none') AND del_ca >= ca))
   FROM bigbrotr.deletion
   WHERE gone = 0 AND author = unhex(event.5)
     AND (tk = 'e' AND k != 5 AND target = eid
          OR tk = 'a' AND repl AND startsWith(target, concat(of_author, d_start))
             AND (target = concat(of_author, d_start) OR length(d_start) = 128)
             AND hex(sipHash128(substring(target, length(of_author) + 1))) = substring(event.6, 1, 32)
          OR tk = 'v' AND target = unhex(event.5))) AS requests,
  repl AND (winner > version
            OR winner != version
               AND (ca > (toUInt64(event.8) + 2) * 86400
                    OR (SELECT count() FROM bigbrotr.presence_changes
                        WHERE repl AND created_at = ca AND id = eid AND seq % 2 = 0
                          AND ca > toUInt64(toUnixTimestamp(noticed_at)) + 86400 AND relay NOT IN (SELECT id FROM bigbrotr.relays WHERE network = 'import')) > 0)) AS replaced,
  -- a relay serves the newest version alone, so its silence says nothing of a version that the record knows to be
  -- replaced: also by one that came after the last day of `current`
  replaced OR (SELECT count() FROM bigbrotr.events
               WHERE repl AND kind = k AND pubkey = unhex(event.5) AND created_at >= ca
                 AND ins > (SELECT max(if(state = 'ok', done_ins, 0)) FROM bigbrotr.derived_state FINAL WHERE tbl = 'current')
                 AND tuple(created_at, bitNot(id)) > version AND created_at <= (toUInt64(ins) + 2) * 86400
                 AND (k < 30000 OR hex(sipHash128(arrayFirst(t -> t[1] = 'd', tags)[2])) = substring(event.6, 1, 32))) > 0
    AS stale,
  k = 62 AND gone = 0 OR requests.1 > 0 AS deleted,
  -- the canonical relays that the author vanished from (0: every relay)
  if(requests.2 > 0, [toUInt32(0)],
     (SELECT groupUniqArray(dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id)) FROM bigbrotr.relays
      WHERE requests.3 > 0 AND url IN (
        SELECT url FROM (SELECT arrayJoin(splitByChar(' ', scope)) AS url FROM bigbrotr.deletion
                         WHERE tk = 'v' AND target = unhex(event.5) AND author = unhex(event.5) AND del_ca >= ca)
        WHERE url IN (SELECT url FROM bigbrotr.relays)))) AS vanished,
  -- since when it can be somewhere: one that is dated ahead was there before its date
  least(ca, if(event.8 = 0, ca, (toUInt64(event.8) + 1) * 86400), 4294967295) AS made,
  -- the readings that ended up to the instant and asked for its time and kind once it could be there
  looked AS (SELECT a.c AS c, started_at, reached <= ca AS is_read, outcome = 'refused' AS is_refused, has(g.held, relay) AS holds,
                    is_read AND NOT has(unread, ca) AND started_at > removal.4
                      -- a reading of a day that recorded no copies would not say that it found it
                      AND insert_day NOT IN (SELECT off FROM bigbrotr.off_days)
                      -- an id that it announced and did not serve has no row when the record did not hold it yet
                      AND (method != 'neg' OR unserved = 0 OR event.8 BETWEEN 1 AND toUInt16(toDate(started_at, 'UTC')) - 1)
                      -- a copy that only a login gets, or that is only announced: another reading is silent on it
                      AND (access = 'auth' OR g.has.1.2 != 'auth') AND (method = 'neg' OR g.has.1.1 != 'neg') AS proves,
                    (toString(method), toString(access), toUnixTimestamp64Milli(started_at), toUnixTimestamp64Milli(ended_at),
                     t_from, t_to, reached, toString(outcome), toString(reason)) AS row
             FROM (SELECT *, dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) AS c
                   FROM bigbrotr.readings FINAL
                   WHERE known = 1 AND ({relay:String} = '' OR relay IN addr) AND method != 'live' AND t_from <= ca AND ca < t_to
                     AND arrayExists(r -> r.1 <= k AND k <= r.2, kinds) AND started_at >= toDateTime64(made, 3, 'UTC')
                     AND ended_at <= t) AS a
             LEFT JOIN copy AS g ON g.c = a.c),
  facts AS (SELECT c, maxIf(started_at, proves AND holds) AS found, argMaxIf((started_at, row), started_at, proves AND NOT holds) AS missed,
                   countIf(is_read) AS reads, argMaxIf(row, started_at, is_read) AS last_read,
                   countIf(is_refused AND NOT is_read) AS refusals, argMaxIf(row, started_at, is_refused AND NOT is_read) AS refused
            FROM looked GROUP BY c),
  'Tuple(change Tuple(method String, access String, import_id Nullable(UInt16), noticed_ms Int64))' AS change_json,
  'Tuple(reading Tuple(method String, access String, started_ms Int64, ended_ms Int64, t_from UInt64, t_to UInt64, reached UInt64, outcome String, reason String))'
    AS reading_json,
  -- why it vanished, for a change that was noticed at this instant
  w -> multiIf(replaced, 'superseded', deleted OR hasAny(vanished, [0, u.id]), 'deleted',
               expires > 0 AND expires <= toUnixTimestamp(w), 'expired', 'unexplained') AS cause_of,
  NOT restricted AND NOT stale AS is_provable,
  if(is_provable, greatest(g.has.2, f.found), g.has.2) AS there,
  is_provable AND notEmpty(f.missed.2.1) AS is_missed,
  multiIf(notEmpty(g.has.1.1) AND there >= greatest(g.lost.2, if(is_missed, f.missed.1, g.lost.2)), if(g.has.1.1 = 'neg', 'announced', 'served'),
          notEmpty(g.lost.1.1) AND NOT restricted AND (empty(g.has.1.1) OR g.lost.2 > there), 'vanished',
          is_missed, 'missed', 'none') AS state,
  if(state = 'vanished', g.lost.1, g.has.1) AS shown
SELECT lower({id:String}) AS id, u.url AS relay,
       multiIf(state IN ('vanished', 'missed'), 'absent', state != 'none', state, 'unknown') AS presence,
       multiIf(presence != 'unknown', NULL, removed > 0, 'removed', restricted, 'restricted_kind', f.reads > 0, 'not_provable',
               f.refusals > 0, 'refused', 'not_asked') AS reason,
       multiIf(state = 'vanished', shown.5, state = 'missed', f.missed.1, NULL) AS absent_as_of,
       if(state = 'vanished', cause_of(shown.5), NULL) AS cause,
       multiIf(state = 'missed', toJSONString(CAST(tuple(f.missed.2), reading_json)),
               state != 'none', toJSONString(CAST(tuple((shown.1, shown.2, shown.3, shown.4)), change_json)),
               reason = 'removed', toJSONString(CAST(tuple(removal.3), 'Tuple(prune Tuple(id UInt64, what String, at_ms Int64))')),
               reason = 'not_provable', toJSONString(CAST(tuple(f.last_read), reading_json)),
               reason = 'refused', toJSONString(CAST(tuple(f.refused), reading_json)),
               '{}') AS proof,
       -- every change that this installation noticed up to the instant, one that says vanished with its cause, else how
       arrayMap(m -> (if(m.2, 'appeared', 'vanished'), toUnixTimestamp64Milli(m.1), if(m.2, m.4, cause_of(m.1))), g.moves) AS moves
FROM (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays WHERE id IN (
        SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) FROM (
          SELECT relay FROM bigbrotr.readings WHERE {relay:String} = '' AND started_at <= t GROUP BY relay
          UNION ALL
          -- a relay that only an import knows gave the event too; the pseudo relay of an import is no relay
          SELECT c AS relay FROM copy
          WHERE {relay:String} = '' AND c NOT IN (SELECT id FROM bigbrotr.relays WHERE network = 'import')
          UNION ALL
          SELECT arrayJoin(addr) AS relay))
      GROUP BY id) AS u
LEFT JOIN copy AS g ON g.c = u.id
LEFT JOIN facts AS f ON f.c = u.id
WHERE known = 1 OR removed > 0
SETTINGS join_use_nulls = 0;

-- Not a view of bb: the facts of each stored event, as event_presence takes them. The rows of one id count as one: the
-- body of the last version, the first insert day.
CREATE OR REPLACE VIEW stored_facts AS
WITH argMax(if(kind BETWEEN 30000 AND 39999, arrayFirst(t -> t[1] = 'd', tags)[2], ''), ver) AS d_tag
SELECT kind, pubkey, created_at, id,
       tuple(toUInt8(1), toUInt8(0), created_at, kind, lower(hex(pubkey)),
             concat(hex(sipHash128(d_tag)), hex(substring(d_tag, 1, 128))),
             argMax(toUInt64OrZero(arrayFirst(t -> t[1] = 'expiration', tags)[2]), ver), min(ins)) AS facts
FROM bigbrotr.events GROUP BY kind, pubkey, created_at, id;

-- Not a view of bb: the facts of the event {id}, one row: with gone = 1 those of its locator row, when the body was
-- removed. A locator row of a stored event with another id is not that row.
CREATE OR REPLACE VIEW event_facts AS
WITH
  unhex({id:String}) AS eid,
  -- the locator rows of the first 8 bytes of the id, and the stored events on them, each by its events key range, as in
  -- event_found. A text that is no whole id names no event.
  (SELECT groupArray((kind, created_at, pk4)) FROM (
     SELECT DISTINCT kind, created_at, pk4 FROM bigbrotr.id_index
     WHERE length(eid) = 32 AND id8 = substring(eid, 1, 8) ORDER BY created_at LIMIT 8)) AS l,
  (SELECT groupArray(((kind, created_at, toFixedString(substring(pubkey, 1, 4), 4)), id, facts)) FROM bigbrotr.stored_facts
   WHERE (startsWith(pubkey, l[1].3) OR startsWith(pubkey, l[2].3) OR startsWith(pubkey, l[3].3) OR startsWith(pubkey, l[4].3)
          OR startsWith(pubkey, l[5].3) OR startsWith(pubkey, l[6].3) OR startsWith(pubkey, l[7].3) OR startsWith(pubkey, l[8].3))
     AND has(l, (kind, created_at, substring(pubkey, 1, 4)))
     -- every id with its first 8 bytes, as a range that the key can use: one author can have any number of events in a second
     AND id BETWEEN toFixedString(substring(eid, 1, 8), 32) AND toFixedString(concat(substring(eid, 1, 8), unhex(repeat('ff', 24))), 32)) AS stored,
  arrayFilter(x -> x.2 = eid, stored) AS body,
  arrayFilter(x -> NOT has(stored.1, x), l) AS lost
SELECT if(notEmpty(body), body[1].3,
          (notEmpty(lost), 1, lost[1].2, lost[1].1, lower(hex(lost[1].3)), '', 0, 0)) AS facts;

CREATE OR REPLACE VIEW bb.presence (
  id           String                  COMMENT 'Event id, lower-case hex.',
  relay        String                  COMMENT 'The canonical relay (relay map).',
  presence     String                  COMMENT 'served, announced (only by NIP-77), absent, or unknown at the instant at.',
  reason       Nullable(String)        COMMENT 'For unknown: not_asked (no reading got to it), refused, not_provable (a reading got to it and cannot say), restricted_kind or removed (an operator removed its copies here); else NULL.',
  absent_as_of Nullable(DateTime64(3)) COMMENT 'For absent: when it was noticed that the event vanished, or the start of the reading that did not find it; else NULL.',
  cause        Nullable(String)        COMMENT 'For an event that vanished: superseded, deleted, expired or unexplained, by the record of now; else NULL.',
  proof        String                  COMMENT 'The evidence as JSON: the change that says so, the reading that did not find it, that cannot say or that was refused, or the prune; {} when there is none.'
) AS
SELECT * EXCEPT (moves) FROM bigbrotr.event_presence(relay = {relay:String}, id = {id:String}, at = {at:DateTime64(3)},
                                      event = (SELECT facts FROM bigbrotr.event_facts(id = {id:String})))
COMMENT 'Did the relay {relay} have the event {id} at the instant {at}: served, announced, absent or unknown (with its reason), and the proof. relay = '''' gives every relay of bb.presence_of.';

CREATE OR REPLACE VIEW bb.presence_of (
  id           String                  COMMENT 'Event id, lower-case hex.',
  relay        String                  COMMENT 'The canonical relay (relay map).',
  presence     String                  COMMENT 'served, announced, absent or unknown at the instant at.',
  reason       Nullable(String)        COMMENT 'For unknown: not_asked (no reading got to it), refused, not_provable (a reading got to it and cannot say), restricted_kind or removed (an operator removed its copies here); else NULL.',
  absent_as_of Nullable(DateTime64(3)) COMMENT 'For absent: when it was noticed that the event vanished, or the start of the reading that did not find it; else NULL.',
  cause        Nullable(String)        COMMENT 'For an event that vanished: superseded, deleted, expired or unexplained, by the record of now; else NULL.',
  proof        String                  COMMENT 'The evidence as JSON, as in bb.presence.'
) AS
SELECT * EXCEPT (moves) FROM bigbrotr.event_presence(relay = '', id = {id:String}, at = {at:DateTime64(3)},
                                      event = (SELECT facts FROM bigbrotr.event_facts(id = {id:String})))
COMMENT 'The presence of the event {id} at the instant {at} on every relay that collect read up to then and every other one that an import names, one row per canonical relay.';

-- The list of the views: one row per view of bb, this one included. `bigbrotr schema docs` renders it into SCHEMA.md
-- with the comments of the views (docs/spec/api.md#sql-views). An example runs as it is, on an empty record too.
CREATE OR REPLACE VIEW bb.help (
  view       String           COMMENT 'The view.',
  family     Enum8('lookup' = 1, 'statistics' = 2, 'scan' = 3) COMMENT 'lookup: takes parameters and reads a key; statistics: what a job computed up to as_of; scan: groups over the record.',
  parameters Nullable(String) COMMENT 'The parameters of a lookup view with their types; NULL for a view that takes none.',
  answers    String           COMMENT 'The question that the view answers.',
  cost       String           COMMENT 'What a read costs; slow: with the columns to filter by.',
  example    String           COMMENT 'A query that runs.'
) AS
SELECT view, family, parameters, answers, cost, example FROM values(
  'view String, family Enum8(''lookup'' = 1, ''statistics'' = 2, ''scan'' = 3), parameters Nullable(String), answers String, cost String, example String',
  ('bb.event_by_id', 'lookup', 'id String',
   'Which event has this id?',
   'ms: one key range of the events',
   'SELECT pubkey, kind, created_at, level, content FROM bb.event_by_id(id = ''9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b'')'),
  ('bb.presence_changes_of', 'lookup', 'id String',
   'On which relays did this event appear, how did it come, and where did it vanish?',
   'ms: the changes of one event',
   'SELECT relay, change, method, noticed_at FROM bb.presence_changes_of(id = ''9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b'') ORDER BY noticed_at'),
  ('bb.presence', 'lookup', 'relay String, id String, at DateTime64(3)',
   'Did this relay have this event at this instant, and what proves it?',
   'under 1 s: the changes of one event and the readings of one relay since then',
   'SELECT presence, reason, absent_as_of FROM bb.presence(relay = ''wss://relay.damus.io'', id = ''9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b'', at = ''2026-12-01 00:00:00.000'')'),
  ('bb.presence_of', 'lookup', 'id String, at DateTime64(3)',
   'On which relays was this event at this instant?',
   'under 1 s: the changes of one event, and the readings of every relay since then',
   'SELECT presence, reason, count() AS relays FROM bb.presence_of(id = ''9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b'', at = ''2026-12-01 00:00:00.000'') GROUP BY presence, reason ORDER BY relays DESC'),
  ('bb.events_of', 'lookup', 'author String, kinds Array(UInt16)',
   'Which events of these kinds did this author sign? An empty list gives every kind.',
   'ms: the key ranges of one author',
   'SELECT kind, count() AS events FROM bb.events_of(author = ''74b5e5ee60b911b3e732c05bad4e1188179bd4ee88d801d71c043fb8d46e9742'', kinds = []) GROUP BY kind ORDER BY events DESC'),
  ('bb.feed', 'lookup', 'kind UInt16',
   'What are the newest 100 events of this kind?',
   'ms: one key range for each of the 100 events',
   'SELECT id, pubkey, created_at, content FROM bb.feed(kind = 1) LIMIT 10'),
  ('bb.tagged', 'lookup', 'name String, value String',
   'Which events have this single-letter tag with this value?',
   'ms up to 100 authors; with more it reads the kinds and months of the events',
   'SELECT kind, count() AS events FROM bb.tagged(name = ''t'', value = ''bitcoin'') GROUP BY kind ORDER BY events DESC'),
  ('bb.coverage', 'lookup', 'relay String, method String, access String',
   'Which stretches of created_at did the readings of this relay get through?',
   'ms: the readings of one relay',
   'SELECT t_from, t_to, kinds, readings FROM bb.coverage(relay = ''wss://relay.damus.io'', method = ''req'', access = ''anon'') ORDER BY t_from'),
  ('bb.author_kind', 'statistics', NULL,
   'How many events of each kind does each key have, and since when?',
   'seconds: one row per key and kind',
   'SELECT kind, count() AS authors, sum(events) AS events FROM bb.author_kind GROUP BY kind ORDER BY events DESC LIMIT 20'),
  ('bb.current', 'statistics', NULL,
   'Which version of each replaceable event is the current one?',
   'seconds: one row per coordinate; give a kind',
   'SELECT count() AS authors, avg(versions) AS versions FROM bb.current WHERE kind = 0'),
  ('bb.deletion', 'statistics', NULL,
   'What did authors ask to delete, and who asked to vanish?',
   'seconds: one row per target and author',
   'SELECT asked, count() AS requests FROM bb.deletion GROUP BY asked ORDER BY asked'),
  ('bb.follows', 'statistics', NULL,
   'Who follows whom now?',
   'seconds: one row per follow',
   'SELECT followed, count() AS followers FROM bb.follows GROUP BY followed ORDER BY followers DESC LIMIT 20'),
  ('bb.relay_list', 'statistics', NULL,
   'Which relays does each author list now (NIP-65)?',
   'under 1 s: one row per author and listed relay',
   'SELECT relay, count(DISTINCT pubkey) AS authors FROM bb.relay_list GROUP BY relay ORDER BY authors DESC LIMIT 20'),
  ('bb.write_relay_span', 'statistics', NULL,
   'Which relays did an author declare for writes at an instant in the past?',
   'under 1 s: one row per version of a list and relay',
   'SELECT relay, count(DISTINCT pubkey) AS authors FROM bb.write_relay_span WHERE t_from <= 1796083200 AND ifNull(t_to > 1796083200, true) AND url IS NOT NULL GROUP BY relay ORDER BY authors DESC LIMIT 20'),
  ('bb.current_profile', 'scan', NULL,
   'What is the current profile of each author?',
   'seconds: it reads the events of kind 0; one author is in bb.events_of',
   'SELECT count() AS profiles, countIf(deletion_requested) AS asked_to_delete FROM bb.current_profile'),
  ('bb.current_follows', 'scan', NULL,
   'What is the current follow list of each author, as signed?',
   'seconds: it reads the events of kind 3; the pairs are in bb.follows',
   'SELECT pubkey, length(tags) AS tags FROM bb.current_follows ORDER BY tags DESC LIMIT 20'),
  ('bb.current_relay_list', 'scan', NULL,
   'What is the current relay list of each author, as signed?',
   'seconds: it reads the events of kind 10002; the relays are in bb.relay_list',
   'SELECT count() AS lists, countIf(deletion_requested) AS asked_to_delete FROM bb.current_relay_list'),
  ('bb.follow_span', 'statistics', NULL,
   'Who followed a key, and from when to when?',
   'seconds on a large record: a filter on a key reads every row; bigbrotr.list_span is sorted by kind and target',
   'SELECT count() AS followers FROM bb.follow_span WHERE followed = ''74b5e5ee60b911b3e732c05bad4e1188179bd4ee88d801d71c043fb8d46e9742'' AND t_to IS NULL'),
  ('bb.mutes', 'statistics', NULL,
   'Who mutes a key in public?',
   'ms: the public mutes of the current lists',
   'SELECT count() AS muted_by FROM bb.mutes WHERE muted = ''74b5e5ee60b911b3e732c05bad4e1188179bd4ee88d801d71c043fb8d46e9742'''),
  ('bb.author_counts', 'statistics', NULL,
   'How many notes and replies did a key sign, and how many reactions and reports did it get?',
   'seconds on a large record: a filter on a key reads every row; bigbrotr.author_counts is sorted by pubkey',
   'SELECT notes, replies, reactions_recd, reports_recd, reports_sent, first_created_at, as_of FROM bb.author_counts WHERE pubkey = ''74b5e5ee60b911b3e732c05bad4e1188179bd4ee88d801d71c043fb8d46e9742'''),
  ('bb.rank', 'statistics', NULL,
   'Which keys are closest to the seeds of this installation?',
   'under 1 s: one row per key of the newest converged run',
   'SELECT pubkey, position, rank, score, followers, run, as_of FROM bb.rank WHERE position <= 20 ORDER BY position'),
  ('bb.rank_runs', 'statistics', NULL,
   'From which seeds and which graph was each ranking computed, and did it converge?',
   'ms: one row per run',
   'SELECT run, as_of, length(seeds) AS seeds, nodes, edges, passes, converged FROM bb.rank_runs ORDER BY run DESC LIMIT 10'),
  ('bb.relay', 'scan', NULL,
   'Which relays does the registry hold, and in which state is each?',
   'ms: one row per relay address',
   'SELECT state, count() AS relays FROM bb.relay GROUP BY state ORDER BY relays DESC'),
  ('bb.relay_check_latest', 'scan', NULL,
   'What did the latest check of each type say of a relay?',
   'ms: a few rows per relay',
   'SELECT type, status, reason, checked_at FROM bb.relay_check_latest WHERE relay = ''wss://relay.damus.io'' ORDER BY type'),
  ('bb.relay_health_day', 'lookup', 'relay String',
   'How often did this relay answer on each day, how fast, and with which NIP-11 document?',
   'ms: the ended days of one relay; seconds with an empty text, which reads those of every relay',
   'SELECT day, health, answered, rounds, open_p50_ms FROM bb.relay_health_day(relay = ''wss://relay.damus.io'') WHERE day >= today() - 30 ORDER BY day'),
  ('bb.event', 'scan', NULL,
   'Anything else over events.',
   'slow: always with a kind and a created_at range',
   'SELECT kind, count() AS events FROM bb.event WHERE kind IN (0, 1, 3) AND created_at >= toUnixTimestamp(now() - INTERVAL 1 DAY) GROUP BY kind ORDER BY events DESC'),
  ('bb.presence_change', 'scan', NULL,
   'Anything else over what appeared on a relay or vanished from it.',
   'slow: always with a kind and a created_at range',
   'SELECT relay, uniqExact(id) AS events FROM bb.presence_change WHERE seq = 0 AND kind = 1 AND created_at >= toUnixTimestamp(now() - INTERVAL 1 DAY) GROUP BY relay ORDER BY events DESC LIMIT 20'),
  ('bb.reading', 'scan', NULL,
   'What did collect ask of a relay, how far did it get, and why did it end?',
   'slow: always with a relay_id',
   'SELECT method, outcome, reason, count() AS readings FROM bb.reading WHERE relay_id = 1 GROUP BY ALL ORDER BY readings DESC'),
  ('bb.derived_state', 'scan', NULL,
   'Up to which insert day is each derived table built?',
   'ms: one row per derived table',
   'SELECT table_name, as_of, state FROM bb.derived_state ORDER BY table_name'),
  ('bb.help', 'scan', NULL,
   'Which view answers my question?',
   'ms: this list',
   'SELECT view, parameters, answers, cost FROM bb.help'))
COMMENT 'The first query of a reader: one row per view of this database, with the question that it answers, what a read costs, and a query that runs.';
