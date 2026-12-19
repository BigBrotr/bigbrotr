-- online
-- The kinds that a session skipped are runs (docs/spec/collect.md#sessions): the filter of a session row holds
-- "skipped":[[first,last],...], or "kept":[[first,last],...] when live lists the kept kinds, every other kind
-- skipped. bb.presence read both as single kinds (Array(UInt16)); ClickHouse reads a list of runs that way as [], so
-- no kind was skipped and a session proved the absence of a kind that admission dropped. Here each run is a pair, and
-- a kind is skipped when it is inside a run of skipped, or inside no run of kept (docs/spec/data.md#presence). A
-- merged file is never edited, so the view is written here again whole, with the same columns and comments. Safe to
-- run again.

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
                  -- the kind is skipped: inside a run [first, last] of skipped, or inside no run of kept
                  if(JSONHas(filter, 'kept'),
                     NOT arrayExists(r -> r.1 <= k AND k <= r.2,
                                     JSONExtract(filter, 'kept', 'Array(Tuple(UInt16, UInt16))')),
                     arrayExists(r -> r.1 <= k AND k <= r.2,
                                 JSONExtract(filter, 'skipped', 'Array(Tuple(UInt16, UInt16))'))) AS skipped,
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
