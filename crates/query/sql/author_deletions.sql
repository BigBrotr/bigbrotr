-- What the relays did since with the events that the author {P} asked to delete (docs/spec/api.md#res-author). {TARGETS}:
-- the place of each tag, its name, its value in hex and the created_at of its request. One row for each tag that names a
-- stored event of the author. Of a relay with a sighting of the event, the last transition since the request says whether
-- it gave the event; with none, a sighting that began since does: the rule of the page of the event.
WITH
  dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) AS canonical,
  targets AS (
    SELECT t.1 AS n, t.2 AS name, unhex(t.3) AS value, t.4 AS asked FROM (SELECT arrayJoin({TARGETS}) AS t)),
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
    SELECT created_at, id, canonical AS r, max(toUnixTimestamp64Milli(first_seen)) AS seen
    FROM bigbrotr.sightings
    WHERE (created_at, id) IN (SELECT created_at, id FROM found)
      AND relay IN (SELECT id FROM bigbrotr.relays WHERE network != 'import')
    GROUP BY created_at, id, r),
  moves AS (
    SELECT created_at, id, canonical AS r, argMax(toString(state), at) AS state, max(toUnixTimestamp64Milli(at)) AS last
    FROM bigbrotr.transitions
    WHERE (created_at, id) IN (SELECT created_at, id FROM found)
    GROUP BY created_at, id, r)
SELECT toUInt32(f.n) AS at, lower(hex(any(f.id))) AS event, any(f.kind) AS kind,
       countIf(h.r > 0 AND m.last >= f.ms AND m.state = 'gone') AS not_returned,
       countIf(h.r > 0 AND if(m.last >= f.ms, m.state = 'back', h.seen >= f.ms)) AS still_served,
       toUInt64(countIf(h.r > 0) - not_returned - still_served) AS not_known
FROM found AS f
LEFT JOIN held AS h ON h.created_at = f.created_at AND h.id = f.id
LEFT JOIN moves AS m ON m.created_at = h.created_at AND m.id = h.id AND m.r = h.r
WHERE f.kind NOT IN (5, 62) AND f.kind NOT IN {RESTRICTED}
GROUP BY at ORDER BY at
