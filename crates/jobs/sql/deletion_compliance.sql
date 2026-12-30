-- What each relay did with the targets of the deletion requests that it has, for the targets of one slice {a} to {b} of
-- the month {m} with the ids {i} to {j} (docs/spec/statistics.md#deletion-compliance). No target of a restricted kind: no
-- check samples it and no audit marks it gone, and beside the public request its count would say what its author has.
INSERT INTO deletion_compliance_slice
WITH
  '^[0-9a-f]{64}$' AS id_form,
  -- what a request can name of each event: its id, its coordinate and its author. A kind 5 has no effect on a request
  refs AS (
    SELECT created_at, id, kind, ref.1 AS tk, ref.2 AS target, ref.3 AS author
    FROM (SELECT created_at, id, kind, pubkey, d FROM month_events
          WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
            AND NOT restricted)
    ARRAY JOIN arrayConcat(
      [('v', substring(pubkey, 1, 32), pubkey)],
      if(kind IN (5, 62), [], [('e', substring(id, 1, 32), pubkey)]),
      if(kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999,
         [('a', concat(toString(kind), ':', lower(hex(pubkey)), ':', d), pubkey)], [])) AS ref),
  -- the targets, each with its requests: of the requests of one author that name it in one way, the last one. A request
  -- to vanish names an author in the way of its scope, and `last` is the id of that request. A scope and a target can be
  -- as long as an event, and many relays give a request, so from here on a hash stands for each; the way '' is every relay
  hit AS (
    SELECT t.created_at AS created_at, t.id AS id, t.kind AS kind, t.tk AS tk, sipHash128(t.target) AS target,
           t.author AS author, d.way AS way, d.until_ca AS until_ca, d.last AS last
    FROM refs AS t
    INNER JOIN (SELECT toString(s.tk) AS tk, s.target AS target, s.author AS author,
                       if(s.scope = '', '', hex(sipHash128(s.scope))) AS way, max(s.del_ca) AS until_ca, max(s.last).2 AS last
                FROM deletion AS s
                WHERE (s.tk, s.target) IN (SELECT tk, target FROM refs) AND s.scope != 'none'
                GROUP BY tk, target, author, way
                -- a scope can be as long as an event: a condition on it after the read holds fewer of them at once
                SETTINGS optimize_move_to_prewhere = 0) AS d
      ON d.tk = t.tk AND d.target = t.target AND d.author = t.author
    WHERE t.tk = 'e' OR d.until_ca >= t.created_at),
  -- those requests, a row for each target of the slice that one names
  requests AS (
    SELECT DISTINCT author, way, until_ca AS created_at, last AS id, tk, target FROM hit WHERE tk = 'v'
    UNION ALL
    SELECT pubkey, '', created_at, id, ref.1, sipHash128(ref.2)
    FROM (SELECT pubkey, created_at, id, argMax(e.tags, e.ver) AS tags
          FROM events AS e
          WHERE e.kind = 5 AND (pubkey, created_at) IN (SELECT author, until_ca FROM hit WHERE tk != 'v')
            AND ins <= {d:UInt16}
          GROUP BY pubkey, created_at, id)
    ARRAY JOIN arrayMap(t -> if(t[1] = 'e', ('e', unhex(t[2])), ('a', t[2])),
                        arrayFilter(t -> t[1] = 'a' OR t[1] = 'e' AND match(t[2], id_form), tags)) AS ref
    WHERE (ref.1, sipHash128(ref.2)) IN (SELECT tk, sipHash128(target) FROM refs)),
  -- the first time that each relay gave each of them
  given AS (
    SELECT q.author AS author, q.way AS way, q.created_at AS created_at, q.tk AS tk, q.target AS target, s.r AS r, s.at AS at
    FROM (SELECT created_at, id, dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r, min(first_seen) AS at
          FROM sightings
          -- the kinds of a request first: the engine reads no other id
          WHERE kind IN (5, 62) AND (created_at, id) IN (SELECT created_at, id FROM requests) AND src = 0
            AND ins <= {d:UInt16}
          GROUP BY created_at, id, r) AS s
    INNER JOIN requests AS q ON q.created_at = s.created_at AND q.id = s.id),
  -- of the relays that a scope names those that gave it, for many scopes can name every relay: one that names any address
  -- of a relay names the relay
  scopes AS (
    SELECT DISTINCT s.author AS author, s.way AS way, dictGetOrDefault('canon', 'canonical', toUInt64(r.id), r.id) AS relay
    FROM (SELECT author, way, url
          FROM (SELECT author, hex(sipHash128(scope)) AS way, splitByChar(' ', scope) AS urls FROM deletion
                WHERE tk = 'v' AND scope NOT IN ('', 'none') AND target IN (SELECT target FROM refs WHERE tk = 'v'))
          ARRAY JOIN urls AS url) AS s
    INNER JOIN relays AS r ON r.url = s.url
    WHERE (author, way, relay) IN (SELECT author, way, r FROM given WHERE way != '')),
  -- the first time that each relay gave a request of the target
  asked AS (
    SELECT h.created_at AS created_at, h.id AS id, any(h.kind) AS kind, q.r AS r, min(q.at) AS t_req
    FROM given AS q
    INNER JOIN hit AS h ON h.author = q.author AND h.way = q.way AND h.until_ca = q.created_at AND h.tk = q.tk
                       AND h.target = q.target
    WHERE h.way = '' OR (h.author, h.way, q.r) IN (SELECT author, way, relay FROM scopes)
    GROUP BY created_at, id, r),
  -- the first time of each method that gave the target to this installation; the request came after one of them
  held AS (
    SELECT s.created_at AS created_at, s.id AS id, q.kind AS kind, s.r AS r, q.t_req AS t_req, s.seen AS seen,
           s.superseded AS superseded, s.open AS open
    FROM (SELECT created_at, id, superseded, copy.1 AS r, copy.2 AS seen, copy.3 AS open
          FROM month_events ARRAY JOIN arrayZip(copies.relay, copies.own, copies.open) AS copy
          WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
            AND notEmpty(copy.2)) AS s
    INNER JOIN asked AS q ON q.created_at = s.created_at AND q.id = s.id AND q.r = s.r
    WHERE arrayMin(s.seen) < q.t_req),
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
               SELECT created_at, id, relay, session FROM samples FINAL
               WHERE claim = 'deleted_target' AND outcome = 'served' AND ins <= {d:UInt16}
                 AND created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})),
             ended)) AS rows
    FROM transitions
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String}) AND ins <= {d:UInt16}
    GROUP BY created_at, id, r),
  checks AS (
    SELECT created_at, id, dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r,
           groupArray((asked_at, outcome = 'served')) AS rows
    FROM samples FINAL
    WHERE claim = 'deleted_target' AND outcome != 'not_checkable' AND ins <= {d:UInt16}
      AND created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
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
SETTINGS max_block_size = 1024, max_joined_block_size_rows = 1024
