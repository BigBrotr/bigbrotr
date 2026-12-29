-- What the relays did since with the events that the author {P} asked to delete (docs/spec/api.md#res-author). {REQUESTS}:
-- the ids of the requests in lower-case hex, in their order; {TIMES}: their created_at. The place of a tag is {N} for each
-- request before its own, and the first {N} `e` and `a` tags of a request count. The tags are read here and never sent: a
-- stranger can write one that is longer than the text of a statement may be. One row for each tag that names a stored
-- event of the author. Of a relay with a sighting of the event, one with a `gone` row since the request and nothing after it
-- did not return the event, and a horizon above the event counts as such a row where it says something of it
-- (docs/spec/data.md#transitions); one that gave the event since, or its id alone, still served or announced it. What a
-- relay answered when it was asked for the event by its id is not read: the key of `samples` begins with the relay.
WITH
  dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) AS canonical,
  targets AS (
    SELECT (indexOf({REQUESTS}, lower(hex(id))) - 1) * {N} + t.1 - 1 AS n, t.2 AS name, t.3 AS value, created_at AS asked
    FROM (
      SELECT created_at, id,
             arraySlice(arrayFilter(t -> t[1] IN ('e', 'a') AND length(t) >= 2, argMax(tags, ver)), 1, {N}) AS named
      FROM bigbrotr.events
      WHERE kind = 5 AND pubkey = {P} AND created_at IN ({TIMES}) AND has({REQUESTS}, lower(hex(id)))
      GROUP BY created_at, id)
    ARRAY JOIN arrayMap((t, i) -> (i, t[1], t[2]), named, arrayEnumerate(named)) AS t),
  ids AS (SELECT n, asked, unhex(value) AS id FROM targets WHERE name = 'e' AND match(value, '^[0-9a-f]{64}$')),
  -- kind:pubkey:d, where d can hold a colon
  addresses AS (
    SELECT n, asked, toUInt16OrZero(splitByChar(':', value)[1]) AS kind, substring(value, position(value, ':') + 66) AS d
    FROM targets
    WHERE name = 'a' AND startsWith(substring(value, position(value, ':')), concat(':', lower(hex({P})), ':'))),
  -- no request has an effect on another one (NIP-09)
  found AS (
    SELECT i.n AS n, i.asked * 1000 AS ms, e.created_at AS created_at, e.id AS id, e.kind AS kind
    FROM ids AS i INNER JOIN (
      SELECT DISTINCT created_at, id, kind FROM bigbrotr.events
      WHERE pubkey = {P} AND id IN (SELECT id FROM ids)
        AND (kind, created_at) IN (SELECT kind, created_at FROM bigbrotr.id_index
                                   WHERE id8 IN (SELECT toFixedString(substring(id, 1, 8), 8) FROM ids))) AS e
      ON e.id = i.id
    UNION ALL
    SELECT n, ms, version.1 AS created_at, bitNot(version.2) AS id, kind
    FROM (
      SELECT a.n AS n, a.asked * 1000 AS ms, a.kind AS kind, max((e.created_at, bitNot(e.id))) AS version
      FROM addresses AS a INNER JOIN (
        SELECT created_at, id, kind,
               if(kind BETWEEN 30000 AND 39999, arrayFirst(t -> t[1] = 'd', tags)[2], '') AS d
        FROM bigbrotr.events
        WHERE pubkey = {P} AND kind IN (SELECT kind FROM addresses)
          AND (kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999)
          AND created_at <= assumeNotNull((SELECT max(asked) FROM addresses))) AS e
        ON e.kind = a.kind AND e.d = a.d
      WHERE e.created_at <= a.asked
      GROUP BY n, ms, kind)),
  held AS (
    SELECT created_at, id, canonical AS r, maxIf(ms, method NOT IN ('neg', 'neg_auth')) AS gave,
           maxIf(ms, method IN ('neg', 'neg_auth')) AS named,
           countIf(NOT endsWith(toString(method), '_auth')) > 0 AS is_open
    FROM (SELECT created_at, id, relay, method, src, toUnixTimestamp64Milli(min(first_seen)) AS ms
          FROM bigbrotr.sightings
          WHERE (created_at, id) IN (SELECT created_at, id FROM found)
            AND relay IN (SELECT id FROM bigbrotr.relays WHERE network != 'import')
          GROUP BY created_at, id, relay, method, src)
    GROUP BY created_at, id, r),
  moves AS (
    SELECT created_at, id, canonical AS r, maxIf((ms, ended_ms), what = 'gone') AS lost,
           maxIf(ms, what = 'served') AS gave, maxIf(ended_ms, what = 'served') AS gave_end,
           maxIf(ms, what = 'announced') AS named, maxIf(ended_ms, what = 'announced') AS named_end
    FROM (
      -- a walk got the event back, and a set of ids announced it
      SELECT created_at, id, relay, toUnixTimestamp64Milli(at) AS ms, toUnixTimestamp64Milli(ended) AS ended_ms,
             multiIf(state = 'gone', 'gone', (relay, session) IN (
               SELECT relay, id FROM bigbrotr.sessions
               WHERE method = 'req' AND (relay, id) IN (
                 SELECT relay, session FROM bigbrotr.transitions
                 WHERE (created_at, id) IN (SELECT created_at, id FROM found) AND state = 'back')), 'served', 'announced') AS what
      FROM bigbrotr.transitions
      WHERE (created_at, id) IN (SELECT created_at, id FROM found))
    GROUP BY created_at, id, r),
  -- the last horizon above each event that a session with no key can tell of, and that of one behind a login: of no kind
  -- that it skipped, and of no replaced version, as a relay lists the newest one alone
  below AS (
    SELECT f.created_at AS created_at, f.id AS id, z.r AS r, maxIf((z.ms, z.ended_ms), z.access = 'anon') AS open,
           maxIf((z.ms, z.ended_ms), z.access = 'auth') AS login
    FROM (SELECT DISTINCT created_at, id, kind FROM found
          WHERE NOT (kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999)
             OR (created_at, id) IN (
               SELECT w.1, bitNot(w.2) FROM (
                 SELECT max(w) AS w FROM bigbrotr.current
                 WHERE pubkey = {P} AND kind IN (SELECT kind FROM found) GROUP BY kind, d))) AS f
    CROSS JOIN (
      -- the newest one above an event tells: without each that a later one of its relay, access, start and kinds covers
      SELECT * FROM (
        SELECT canonical AS r, toString(access) AS access, t_from, t_min, skipped, toUnixTimestamp64Milli(at) AS ms,
               toUnixTimestamp64Milli(ended) AS ended_ms,
               max(t_min) OVER (PARTITION BY r, access, skipped, t_from ORDER BY at DESC, t_min DESC
                                ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) AS later
        FROM bigbrotr.retention
        WHERE canonical IN (SELECT r FROM held)
          -- one from before the first request changes no number
          AND ended >= fromUnixTimestamp64Milli(assumeNotNull((SELECT toInt64(min(ms)) FROM found)))
          AND t_min > assumeNotNull((SELECT min(created_at) FROM found)))
      WHERE t_min > later) AS z
    WHERE z.t_from <= f.created_at AND f.created_at < z.t_min
      AND NOT arrayExists(k -> f.kind BETWEEN k.1 AND k.2, z.skipped)
    GROUP BY created_at, id, r),
  since AS (
    -- A session says what it says at some second between its start and its end (docs/spec/data.md#two-times). What the
    -- relay gave is after the request when the session began after it, and after a removal when it ended after that one
    -- began. A removal is one since the request when its session ended after it.
    SELECT h.created_at AS created_at, h.id AS id, h.r AS r, greatest(h.gave, m.gave) AS gave,
           greatest(gave, h.named, m.named) AS came, greatest(h.gave, m.gave_end) AS gave_end,
           greatest(gave_end, h.named, m.named_end) AS came_end,
           greatest(m.lost, b.login, if(h.is_open, b.open, (0, 0))) AS lost
    FROM held AS h
    LEFT JOIN moves AS m ON m.created_at = h.created_at AND m.id = h.id AND m.r = h.r
    LEFT JOIN below AS b ON b.created_at = h.created_at AND b.id = h.id AND b.r = h.r)
SELECT toUInt32(f.n) AS at, lower(hex(any(f.id))) AS event, any(f.kind) AS kind,
       countIf(s.r > 0 AND s.gave >= f.ms AND s.gave_end > s.lost.1) AS still_served,
       toUInt64(countIf(s.r > 0 AND s.came >= f.ms AND s.came_end > s.lost.1) - still_served) AS still_announced,
       countIf(s.r > 0 AND s.lost.2 >= f.ms AND s.lost.1 >= s.came_end) AS not_returned,
       toUInt64(countIf(s.r > 0) - not_returned - still_served - still_announced) AS not_known
FROM found AS f
LEFT JOIN since AS s ON s.created_at = f.created_at AND s.id = f.id
WHERE f.kind NOT IN (5, 62) AND f.kind NOT IN {RESTRICTED}
GROUP BY at ORDER BY at
