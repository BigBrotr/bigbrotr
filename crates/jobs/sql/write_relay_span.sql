-- The kind 10002 versions of the authors whose key starts with the byte {c}, each with the span in which it held, for
-- the URL rules (docs/spec/statistics.md#write-relay-span): one row with the url '' per version, and one per relay with
-- no marker or write. A version competes by the rules of current: not more than 86,400 s after its arrival, and at an
-- equal created_at the lowest id last, so the other spans are empty. {d}: the last insert day that current holds.
WITH v AS (
  SELECT pubkey, created_at, id, argMax(events.tags, events.ver) AS tg, argMax(events.level, events.ver) AS lvl,
         min(ins) AS fi
  FROM events
  WHERE kind = 10002 AND ins <= {d:UInt16}
    AND pubkey BETWEEN toFixedString(char({c:UInt8}), 32)
                   AND toFixedString(concat(char({c:UInt8}), repeat(char(255), 31)), 32)
  GROUP BY pubkey, created_at, id),
a AS (
  SELECT p.created_at AS created_at, p.id AS id, min(p.fs) AS fs
  FROM (
    SELECT created_at, id, dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r,
           min(ins) AS mi, argMin(first_seen, (ins, first_seen)) AS fs
    FROM sightings
    WHERE (created_at, id) IN (SELECT created_at, id FROM v)
      AND relay NOT IN (SELECT id FROM relays WHERE network = 'import')
    GROUP BY created_at, id, r) AS p
  INNER JOIN v ON v.created_at = p.created_at AND v.id = p.id
  WHERE p.mi <= v.fi
  GROUP BY p.created_at, p.id),
c AS (
  SELECT v.pubkey AS pubkey, v.created_at AS created_at, v.id AS id, v.tg AS tg, v.lvl AS lvl,
         leadInFrame(v.created_at, 1, toUInt64(18446744073709551615))
           OVER (PARTITION BY v.pubkey ORDER BY v.created_at ASC, v.id DESC
                 ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING) AS t_to
  FROM v LEFT JOIN a ON a.created_at = v.created_at AND a.id = v.id
  WHERE v.created_at
        <= toUInt64(toUnixTimestamp(ifNull(a.fs, toDateTime64(toDate(v.fi) + 1, 3, 'UTC')))) + 86400)
SELECT hex(pubkey) AS author, '' AS url, created_at AS t_from, t_to, hex(id) AS list, toUInt8(lvl != 'meta') AS known
FROM c
UNION ALL
SELECT hex(pubkey), t[2], created_at, t_to, hex(id), 1
FROM c ARRAY JOIN tg AS t
WHERE lvl != 'meta' AND t[1] = 'r' AND t[2] != '' AND t[3] IN ('', 'write')
SETTINGS join_use_nulls = 1
