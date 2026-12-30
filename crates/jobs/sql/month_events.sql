-- The events of the slice {a} to {b} of a month with the ids {i} to {j}, one row each, with all that the monthly tables
-- ask of an event (docs/spec/statistics.md#month-events): its facts, the removal rules that hold for it, and its copies,
-- one per canonical relay seen holding it. From the rows up to the insert day {d}. A pseudo relay of an import holds
-- nothing. The bodies come from month_bodies. A list and a request to vanish can name every relay, and an author can have
-- many events: of both an event has only the relays with a copy of it.
INSERT INTO month_events_slice
WITH
  -- a pair has a removal in force at the end of {d} when its newest gone row, or the horizon above created_at, has no
  -- back row after it and no sighting, by any method, at or after it (docs/spec/data.md#presence)
  moved AS (
    SELECT created_at, id, dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r,
           maxIf((at, ended), state = 'gone') AS gone, maxIf(ended, state = 'back') AS back_at
    FROM transitions
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String}) AND ins <= {d:UInt16}
    GROUP BY created_at, id, r),
  audits AS (
    SELECT r, groupArray((t_from, t_to, skipped, last, auth)) AS rows
    FROM (SELECT relay AS r, t_from, t_to, skipped, auth, max(asked_at) AS last
          FROM ok_windows(a = {a:UInt64}, b = {b:UInt64}, d = {d:UInt16})
          WHERE audit GROUP BY r, t_from, t_to, skipped, auth)
    GROUP BY r),
  authors AS (
    SELECT pubkey FROM month_bodies
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})),
  -- the versions of their lists in force in the slice: an author can have more than the memory holds
  lists AS (
    SELECT pubkey, t_from, known, relay FROM month_lists_part
    WHERE pubkey IN (SELECT pubkey FROM authors) AND t_from <= {b:UInt64} AND t_to > {a:UInt64}),
  -- the relays with a copy of an event that its author vanished from at or after it: most slices have no such author, and
  -- then no sighting is read for it
  left_pairs AS (
    SELECT p.created_at AS created_at, p.id AS id, p.r AS r
    FROM (SELECT created_at, id, dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r FROM sightings
          WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
            AND ins <= {d:UInt16} AND (created_at, id) IN (
              SELECT created_at, id FROM month_bodies
              WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
                AND pubkey IN (SELECT author FROM month_vanished_part WHERE relay != 0 AND author IN (SELECT pubkey FROM authors)))) AS p
    INNER JOIN (SELECT DISTINCT created_at, id, pubkey FROM month_bodies
                WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
                  AND pubkey IN (SELECT author FROM month_vanished_part WHERE relay != 0 AND author IN (SELECT pubkey FROM authors))) AS e
      ON e.created_at = p.created_at AND e.id = p.id
    INNER JOIN (SELECT author, relay, until_ca FROM month_vanished_part
                WHERE relay != 0 AND author IN (SELECT pubkey FROM authors)) AS v ON v.author = e.pubkey AND v.relay = p.r
    WHERE v.until_ca >= p.created_at),
  seen AS (
    SELECT p.created_at AS created_at, p.id AS id, any(p.k) AS kind, min(p.since) AS first,
           has({restricted:Array(UInt16)}, kind) AS restricted,
           groupArray((p.r, p.given, p.served,
                       -- an audit of the event: its window holds it, it asked the kind, it began after the first
                       -- sighting, and it was authenticated when only such sessions got the event
                       arrayExists(w -> w.1 <= p.created_at AND p.created_at < w.2 AND w.4 > p.since AND (w.5 OR p.open)
                                        AND NOT arrayExists(s -> s.1 <= p.k AND p.k <= s.2, w.3), audits.rows),
                       p.since, p.own, p.open,
                       -- the newest horizon above it: an anonymous one counts for no event that only authenticated
                       -- sessions got
                       if(p.open, s.last, s.last_auth) > p.last_seen AND if(p.open, s.last, s.last_auth) >= m.back_at,
                       m.gone.1 > p.last_seen AND m.gone.1 >= m.back_at,
                       m.gone.2)) AS copies
    FROM (
      SELECT created_at, id, dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r, any(kind) AS k,
             max(method NOT IN ('neg', 'neg_auth')) AS given,
             max(src = 0 AND method NOT IN ('neg', 'neg_auth', 'import')) AS served,
             max(NOT endsWith(toString(method), '_auth')) AS open,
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
    -- one row each, however many horizons and kinds a relay has
    ASOF LEFT JOIN horizon_kinds(a = {a:UInt64}, b = {b:UInt64}, d = {d:UInt16}) AS q ON q.r = p.r AND q.k_from <= p.k
    ASOF LEFT JOIN horizon_steps(a = {a:UInt64}, b = {b:UInt64}, d = {d:UInt16}) AS s
      ON s.r = p.r AND s.k_from = q.k_from AND s.t_from <= p.created_at
    GROUP BY p.created_at, p.id)
SELECT c.created_at, c.id, c.kind, e.pubkey, e.content_len, e.d, c.restricted,
       e.superseded OR e.unplaced AND c.created_at > toUInt64(toUnixTimestamp(c.first)) + 86400 AS is_superseded,
       e.deleted,
       -- a flag beside each copy: an array that a function over the copies looks into stands in memory once for each copy
       arrayConcat(if(w.hit = 1 AND w.until_ca >= c.created_at, [toUInt32(0)], []) AS every,
                   arrayFilter((r, is_left) -> is_left, c.copies.1,
                               arrayMap(r -> (c.created_at, c.id, r) IN (SELECT created_at, id, r FROM left_pairs), c.copies.1) AS lefts)),
       e.expires,
       l.known, arrayFilter(r -> (e.pubkey, l.t_from, r) IN (SELECT pubkey, t_from, relay FROM lists), c.copies.1), c.first,
       arrayMap((x, is_left) -> (x.1, x.2, x.3, x.4, x.5, x.6, x.7,
                      -- below a horizon a replaced version is not proven gone (docs/spec/data.md#silence)
                      multiIf(c.restricted, '', x.8 AND NOT is_superseded, 'retention', NOT x.9, '',
                              is_superseded, 'superseded',
                              e.deleted OR is_left OR notEmpty(every), 'deleted',
                              e.expires > 0 AND e.expires <= toUnixTimestamp(x.10), 'expired', 'unexplained')), c.copies, lefts)
FROM seen AS c
LEFT JOIN event_causes(a = {a:UInt64}, b = {b:UInt64}, i = {i:String}, j = {j:String}, d1 = 1, d2 = 0,
                       gone = 0, source = '^month_bodies$') AS e ON e.created_at = c.created_at AND e.id = c.id
LEFT JOIN (SELECT author, until_ca, 1 AS hit FROM month_vanished_part
           WHERE relay = 0 AND author IN (SELECT pubkey FROM authors)) AS w ON w.author = e.pubkey
ASOF LEFT JOIN (SELECT pubkey, t_from, known FROM lists WHERE relay = 0) AS l ON l.pubkey = e.pubkey AND l.t_from <= c.created_at
SETTINGS join_use_nulls = 0
