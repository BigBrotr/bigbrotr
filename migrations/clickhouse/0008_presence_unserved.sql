-- online
-- The unserved ids of a NIP-77 session prove no absence (docs/spec/data.md#presence, docs/spec/collect.md#nip77). A
-- neg session ends ok and covers its window with ids that the relay announced and never served: their count in
-- missing, the first 100 in unserved. bb.presence takes these ids out of the proof of absence of that session: E
-- when E is in unserved, every id of the window when missing is above the length of unserved. bb.session says what
-- the two columns hold, in the words of docs/spec/data.md#sessions. A merged file is never edited, so the two views
-- are written here again whole. Each statement is safe to run again.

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
  missing       UInt64                          COMMENT 'neg: ids unserved by the relay (docs/spec/collect.md#nip77).',
  remote_ids    UInt64                          COMMENT 'neg: size of the set of the relay for the window; 0 for req and live.',
  bytes         UInt64                          COMMENT 'Bytes received in the session.',
  messages      UInt64                          COMMENT 'Relay messages received.',
  pages         UInt32                          COMMENT 'REQ pages or NEG-MSG rounds.',
  rejected      Map(String, UInt32)             COMMENT 'Copies not stored, by reason.',
  unserved      Array(String)                   COMMENT 'neg: the first 100 unserved ids, lower-case hex.',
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

-- The presence rule of v0.3 (docs/spec/data.md#presence), for one canonical relay or, with relay_url = '', for every
-- relay that collect read up to {at}: a session started, or a connection row of collect in checks. A neg session
-- proves no absence of its unserved ids: the relay said that it holds them.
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
                  -- the relay announced the id and did not serve it: in unserved, or one of the ids past its 100
                  method = 'neg' AND (has(unserved, eid) OR missing > length(unserved)) AS unserved_e,
                  t_from <= ca AND ca < t_to AND NOT skipped AND NOT saturated AND NOT unserved_e AS proves
           FROM (SELECT s.*, x.c AS c FROM bigbrotr.sessions AS s FINAL INNER JOIN addr AS x ON x.a = s.relay
                 WHERE s.relay IN (SELECT a FROM addr))
           WHERE known = 1 AND method IN ('req', 'neg') AND status != 'open' AND ended <= t),
  facts AS (SELECT c,
                   countIf(proves) AS proving,
                   maxIf(ended, proves) AS absent_at,
                   argMaxIf(tuple(id, toString(method), toString(access), t_from, t_to, toString(status),
                                  toUnixTimestamp64Milli(ended)), ended, proves) AS proving_session,
                   countIf(asked AND (status = 'inconsistent' OR skipped OR saturated OR unserved_e)) AS unprovable,
                   argMaxIf(tuple(id, toString(method), toString(access), t_from, t_to, toString(status),
                                  toUnixTimestamp64Milli(ended)), ended,
                            asked AND (status = 'inconsistent' OR skipped OR saturated OR unserved_e))
                     AS unprovable_session,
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
