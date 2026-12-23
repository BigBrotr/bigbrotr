-- The events of the slice {a} to {b} of a month with the ids {i} to {j}, one row each, with all that the monthly tables
-- ask of an event (docs/spec/statistics.md#month-events): its facts, the removal rules that hold for it, the write
-- relays of its author at created_at, and its copies, one per canonical relay seen holding it. From the rows up to the
-- insert day {d}. A pseudo relay of an import holds nothing. The bodies come from month_bodies.
INSERT INTO month_events_slice
WITH
  toDateTime64(toDate({d:UInt16}) + 1, 3, 'UTC') AS cut,
  toDateTime64(0, 3, 'UTC') AS never,
  -- a pair has a removal in force at the end of {d} when its newest gone row, or the horizon above created_at, has no
  -- back row after it and no sighting, by any method, at or after it (docs/spec/data.md#presence)
  moved AS (
    SELECT created_at, id, dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r,
           maxIf(at, state = 'gone') AS gone_at, maxIf(at, state = 'back') AS back_at
    FROM transitions
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String}) AND at < cut
    GROUP BY created_at, id, r),
  -- per relay the newest horizon above created_at, as steps: it holds from t_from up to the next step
  steps AS (
    SELECT r, p.1 AS t_from, p.2 AS below_at
    FROM (SELECT dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r, groupArray((t_from, t_min, at)) AS rows
          FROM retention WHERE t_from <= {b:UInt64} AND t_min > {a:UInt64} AND at < cut GROUP BY r)
    ARRAY JOIN arrayMap(t -> (t, arrayMax(arrayMap(x -> if(x.1 <= t AND t < x.2, x.3, never), rows))),
                        arraySort(arrayDistinct(arrayConcat(rows.1, rows.2)))) AS p),
  audits AS (
    SELECT r, groupArray((t_from, t_to, skipped, last)) AS rows
    FROM (SELECT relay AS r, t_from, t_to, skipped, max(ended) AS last
          FROM ok_windows(a = {a:UInt64}, b = {b:UInt64}, d = {d:UInt16})
          WHERE audit GROUP BY r, t_from, t_to, skipped)
    GROUP BY r),
  -- the write relays of each version of a list that held for some time; none for a version that is stored with no tags
  lists AS (
    SELECT w.pubkey AS pubkey, w.t_from AS t_from, max(w.tags_known) AS known,
           groupUniqArrayIf(dictGetOrDefault('canon', 'canonical', toUInt64(r.id), r.id), r.id != 0) AS relays
    FROM write_relay_span AS w FINAL LEFT JOIN relays AS r ON r.url = w.url
    WHERE w.t_from < w.t_to AND w.marker IN ('', 'write') AND w.pubkey IN (
      SELECT pubkey FROM month_bodies
      WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String}))
    GROUP BY w.pubkey, w.t_from),
  seen AS (
    SELECT p.created_at AS created_at, p.id AS id, any(p.k) AS kind, min(p.since) AS first,
           has({restricted:Array(UInt16)}, kind) AS restricted,
           groupArray((p.r, p.given, p.served,
                       -- an audit of the event: its window holds it, it asked the kind, and it ended after the first
                       -- sighting
                       arrayExists(w -> w.1 <= p.created_at AND p.created_at < w.2 AND w.4 > p.since
                                        AND NOT arrayExists(s -> s.1 <= p.k AND p.k <= s.2, w.3), audits.rows),
                       p.since, p.own,
                       multiIf(s.below_at > p.last_seen AND s.below_at >= m.back_at, 2,
                               m.gone_at > p.last_seen AND m.gone_at >= m.back_at, 1, 0),
                       m.gone_at)) AS copies
    FROM (
      SELECT created_at, id, dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r, any(kind) AS k,
             max(method NOT IN ('neg', 'neg_auth')) AS given,
             max(src = 0 AND method NOT IN ('neg', 'neg_auth', 'import')) AS served,
             min(at) AS since, max(at) AS last_seen, groupArrayIf(at, src = 0) AS own
      FROM (SELECT created_at, id, relay, method, src, any(s.kind) AS kind, min(first_seen) AS at
            FROM sightings AS s
            WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
              AND ins <= {d:UInt16}
              AND relay NOT IN (SELECT id FROM relays WHERE network = 'import')
            GROUP BY created_at, id, relay, method, src)
      GROUP BY created_at, id, r) AS p
    LEFT JOIN moved AS m ON m.created_at = p.created_at AND m.id = p.id AND m.r = p.r
    LEFT JOIN audits ON audits.r = p.r
    ASOF LEFT JOIN steps AS s ON s.r = p.r AND s.t_from <= p.created_at
    GROUP BY p.created_at, p.id)
SELECT c.created_at, c.id, c.kind, e.pubkey, e.content_len, e.d, e.named, c.restricted,
       e.superseded OR e.unplaced AND c.created_at > toUInt64(toUnixTimestamp(c.first)) + 86400 AS is_superseded,
       e.deleted, e.vanished, e.expires, l.known, l.relays, c.first,
       arrayMap(x -> (x.1, x.2, x.3, x.4, x.5, x.6,
                      multiIf(c.restricted OR x.7 = 0, '', x.7 = 2, 'retention', is_superseded, 'superseded',
                              e.deleted OR hasAny(e.vanished, [0, x.1]), 'deleted',
                              e.expires > 0 AND e.expires <= toUnixTimestamp(x.8), 'expired', 'unexplained')), c.copies)
FROM seen AS c
LEFT JOIN event_causes(a = {a:UInt64}, b = {b:UInt64}, i = {i:String}, j = {j:String}, since = never, until = never,
                       gone = 0, source = '^month_bodies$') AS e ON e.created_at = c.created_at AND e.id = c.id
ASOF LEFT JOIN lists AS l ON l.pubkey = e.pubkey AND l.t_from <= c.created_at
SETTINGS join_use_nulls = 0
