-- What each relay did with the targets of the deletion requests that it has, for the targets of one slice {a} to {b} of
-- the month {m} with the ids {i} to {j} (docs/spec/statistics.md#deletion-compliance). No target of a restricted kind: no
-- check samples it and no audit marks it gone, and beside the public request its count would say what its author has. The
-- requests and the checks stand in tables that are made once for the month: deletion_asked, _vanished and _checked.
INSERT INTO deletion_compliance_slice
WITH
  toDateTime64('2299-12-31 00:00:00', 3, 'UTC') AS never,
  -- each target on each relay that held it, with the first time of each method that gave it to this installation
  copies AS (
    SELECT created_at, id, kind, pubkey, superseded, copy.1 AS r, copy.2 AS seen, copy.3 AS open
    FROM month_events ARRAY JOIN arrayZip(copies.relay, copies.own, copies.open) AS copy
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
      AND NOT restricted AND (deleted OR notEmpty(vanished)) AND notEmpty(copy.2)),
  hits AS (
    SELECT created_at, id, author, until_ca, tk, target FROM deletion_hits_part
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})),
  -- the first time that the relay gave a request of the target; the request came after a copy
  held AS (
    SELECT s.created_at AS created_at, s.id AS id, s.kind AS kind, s.r AS r, s.seen AS seen, s.superseded AS superseded,
           s.open AS open, least(if(q.hit = 1, q.at, never), if(v.hit = 1, v.at, never)) AS t_req
    FROM copies AS s
    LEFT JOIN (SELECT h.created_at AS created_at, h.id AS id, a.relay AS relay, min(a.at) AS at, 1 AS hit
               FROM hits AS h
               INNER JOIN (SELECT * FROM deletion_asked_part
                           WHERE (author, until_ca, tk, target) IN (SELECT author, until_ca, tk, target FROM hits)) AS a
                 ON a.author = h.author AND a.until_ca = h.until_ca AND a.tk = h.tk AND a.target = h.target
               GROUP BY created_at, id, relay) AS q ON q.created_at = s.created_at AND q.id = s.id AND q.relay = s.r
    -- of the requests to vanish at or after the target the one that came first. Those after the slice count as one: an
    -- author can have many
    ASOF LEFT JOIN (SELECT author, relay, up_to, min(first) OVER (PARTITION BY author, relay ORDER BY up_to DESC) AS at, 1 AS hit
                    FROM (SELECT author, relay, least(until_ca, {b:UInt64}) AS up_to, min(at) AS first FROM deletion_vanished_part
                          WHERE until_ca >= {a:UInt64} AND author IN (SELECT pubkey FROM copies)
                          GROUP BY author, relay, up_to)) AS v
      ON v.author = s.pubkey AND v.relay = s.r AND v.up_to >= s.created_at
    WHERE t_req < never AND arrayMin(s.seen) < t_req),
  -- served: the relay gave the event to the session, in its pages or by its id
  moves AS (
    SELECT created_at, id, dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r,
           groupArray((at, toString(state), (relay, session) IN (
             SELECT relay, id FROM sessions
             WHERE method = 'req' AND (relay, id) IN (
               SELECT relay, session FROM transitions
               WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
                 AND state = 'back'))
             OR (created_at, id, relay, session) IN (
               SELECT created_at, id, relay, session FROM deletion_checked_part
               WHERE is_served AND created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})),
             ended)) AS rows
    FROM transitions
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String}) AND ins <= {d:UInt16}
    GROUP BY created_at, id, r),
  checks AS (
    SELECT created_at, id, dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r,
           groupArray((at, is_served)) AS rows
    FROM deletion_checked_part
    WHERE is_known AND created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
    GROUP BY created_at, id, r),
  -- every one, as the first says whether a target was gone when its request came
  horizons AS (
    SELECT r, k_from, groupArray((at, t_from, t_min, auth, ended)) AS rows
    FROM horizon_ranges(a = {a:UInt64}, b = {b:UInt64}, d = {d:UInt16}, every = 1) GROUP BY r, k_from),
  audits AS (
    SELECT relay AS r, groupArray((asked_at, t_from, t_to, skipped, auth, ended)) AS rows
    FROM ok_windows(a = {a:UInt64}, b = {b:UInt64}, d = {d:UInt16}) WHERE audit GROUP BY r)
SELECT {m:UInt32}, r, kind, count(), countIf(class = 1), countIf(class = 2), countIf(class = 3), {d:UInt16}
FROM (
  SELECT h.r AS r, h.kind AS kind, h.t_req AS t_req, h.created_at AS ca, arrayMax(h.seen) AS last_seen,
         -- the horizons that prove something of the target (docs/spec/data.md#silence)
         arrayMap(z -> (z.1, z.5), arrayFilter(z -> z.2 <= ca AND ca < z.3 AND NOT h.superseded AND (z.4 OR h.open), horizons.rows)) AS below,
         -- 2 a sighting, 1 a removal, 0 a back, 3 that the relay served the target by id or to a walk, and 4 an audit
         -- that asked for the target, after the marks of its time. A removal has its place at the start of its session, a
         -- back at the end, and neither is known before the end (docs/spec/data.md#two-times): the last number. An audit has
         -- its place at the end too, after its own rows, and the last number is its start: what it says is of that time
         arraySort(arrayConcat(arrayMap(t -> (t, 2, t), h.seen),
                               arrayMap(t -> if(t.2 = 'gone', (t.1, 1, t.4), (t.4, if(t.3, 3, 0), t.4)), moves.rows),
                               arrayMap(t -> (t.1, 1, t.2), below),
                               arrayMap(c -> (c.1, 3, c.1), arrayFilter(c -> c.2, checks.rows)),
                               arrayMap(w -> (w.6, 4, w.1), arrayFilter(
                                 w -> w.2 <= ca AND ca < w.3 AND NOT arrayExists(k -> k.1 <= kind AND kind <= k.2, w.4)
                                      AND (w.5 OR h.open), audits.rows)))) AS marks,
         -- each audit as the last mark before it: a removal is in force at a time when that mark is 1. A lambda over the
         -- audits that looks into the marks would hold a copy of them for each audit
         arrayFill(k -> k.2 != 4, marks) AS states,
         -- 1 served, 2 announced, 3 removed; 0 nothing
         arrayConcat(
           arrayMap(c -> (c.1, if(c.2, 1, 3)), checks.rows),
           arrayMap(t -> (t.1, multiIf(t.2 = 'gone', 3, t.3, 1, 2)), moves.rows),
           arrayMap(t -> (t.1, 3), below),
           -- an audit that finds no removal says no more than the relay said before: one that serves the target can leave
           -- it out of its list. Its silence about a replaced version is no announcement (docs/spec/data.md#silence)
           arrayMap((k, s) -> (k.3, multiIf(k.2 != 4, 0, s.2 = 1, 3, s.2 = 3, 1, h.superseded, 0, 2)), marks, states)) AS said,
         -- what the relay said an hour after the request or later, and no removal that a sighting came after
         arrayLast(e -> 1, arraySort(arrayFilter(
           e -> e.2 != 0 AND e.1 > t_req + toIntervalHour(1) AND (e.2 != 3 OR e.1 > last_seen), said))).2 AS class
  FROM held AS h
  LEFT JOIN moves ON moves.created_at = h.created_at AND moves.id = h.id AND moves.r = h.r
  LEFT JOIN checks ON checks.created_at = h.created_at AND checks.id = h.id AND checks.r = h.r
  ASOF LEFT JOIN horizon_kinds(a = {a:UInt64}, b = {b:UInt64}, d = {d:UInt16}) AS q ON q.r = h.r AND q.k_from <= h.kind
  LEFT JOIN horizons ON horizons.r = h.r AND horizons.k_from = q.k_from
  LEFT JOIN audits ON audits.r = h.r
  -- a target that was gone when the request came is not one that the relay held
  WHERE arrayLast(k -> k.3 <= t_req, states).2 != 1)
GROUP BY r, kind
-- a target carries each audit and each horizon of its relay: small blocks bound them
SETTINGS max_block_size = 1024, max_joined_block_size_rows = 1024, join_use_nulls = 0
