-- What the relays did since with the events that the author {P} asked to delete (docs/spec/api.md#res-author). {REQUESTS}:
-- the ids of the requests in lower-case hex, in their order; {TIMES}: their created_at. The place of a tag is {N} for each
-- request before its own, and the first {N} `e` and `a` tags of a request count. The tags are read here and never sent: a
-- stranger can write one that is longer than the text of a statement may be. One row for each tag that names a stored
-- event of the author. Of a relay with a sighting of the event, one with a `gone` row since the request and nothing after it
-- did not return the event; one that gave the event since, or its id alone, still served or announced it. The horizons are
-- on the page of the event.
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
           maxIf(ms, method IN ('neg', 'neg_auth')) AS named
    FROM (SELECT created_at, id, relay, method, src, toUnixTimestamp64Milli(min(first_seen)) AS ms
          FROM bigbrotr.sightings
          WHERE (created_at, id) IN (SELECT created_at, id FROM found)
            AND relay IN (SELECT id FROM bigbrotr.relays WHERE network != 'import')
          GROUP BY created_at, id, relay, method, src)
    GROUP BY created_at, id, r),
  moves AS (
    SELECT created_at, id, canonical AS r, maxIf(ms, what = 'gone') AS lost, maxIf(ms, what = 'served') AS gave,
           maxIf(ms, what = 'announced') AS named
    FROM (
      -- a walk got the event back, and a set of ids announced it
      SELECT created_at, id, relay, toUnixTimestamp64Milli(at) AS ms,
             multiIf(state = 'gone', 'gone', (relay, session) IN (
               SELECT relay, id FROM bigbrotr.sessions
               WHERE method = 'req' AND (relay, id) IN (
                 SELECT relay, session FROM bigbrotr.transitions
                 WHERE (created_at, id) IN (SELECT created_at, id FROM found) AND state = 'back')), 'served', 'announced') AS what
      FROM bigbrotr.transitions
      WHERE (created_at, id) IN (SELECT created_at, id FROM found))
    GROUP BY created_at, id, r)
SELECT toUInt32(f.n) AS at, lower(hex(any(f.id))) AS event, any(f.kind) AS kind,
       countIf(h.r > 0 AND greatest(h.gave, m.gave) >= f.ms AND greatest(h.gave, m.gave) > m.lost) AS still_served,
       toUInt64(countIf(h.r > 0 AND greatest(h.gave, m.gave, h.named, m.named) >= f.ms
                        AND greatest(h.gave, m.gave, h.named, m.named) > m.lost) - still_served) AS still_announced,
       countIf(h.r > 0 AND m.lost >= f.ms AND m.lost >= greatest(h.gave, m.gave, h.named, m.named)) AS not_returned,
       toUInt64(countIf(h.r > 0) - not_returned - still_served - still_announced) AS not_known
FROM found AS f
LEFT JOIN held AS h ON h.created_at = f.created_at AND h.id = f.id
LEFT JOIN moves AS m ON m.created_at = h.created_at AND m.id = h.id AND m.r = h.r
WHERE f.kind NOT IN (5, 62) AND f.kind NOT IN {RESTRICTED}
GROUP BY at ORDER BY at
