-- The kind 3 versions of the authors whose key starts with the byte {c}, each with the span in which it held
-- (docs/spec/statistics.md#follow-span): one row with the zero key per version, and one per key that it follows, by the
-- rules of follows. A version competes as in write_relay_span. {d}: the last insert day that current holds.
INSERT INTO follow_span_next
WITH v AS (
  SELECT pubkey, created_at, id, argMax(events.tags, events.ver) AS tg, argMax(events.level, events.ver) AS lvl,
         min(ins) AS fi
  FROM events
  WHERE kind = 3 AND ins <= {d:UInt16}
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
  SELECT v.pubkey AS pubkey, v.created_at AS created_at, v.id AS id, v.lvl AS lvl, v.fi AS fi,
         if(v.lvl = 'meta', [], arrayDistinct(arrayFilter(
           k -> match(k, '^[0-9a-f]{64}$') AND k != repeat('0', 64) AND unhex(k) != v.pubkey,
           arrayMap(t -> t[2], arrayFilter(t -> t[1] = 'p', v.tg))))) AS followed,
         leadInFrame(v.created_at, 1, toUInt64(18446744073709551615))
           OVER (PARTITION BY v.pubkey ORDER BY v.created_at ASC, v.id DESC
                 ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING) AS t_to
  FROM v LEFT JOIN a ON a.created_at = v.created_at AND a.id = v.id
  WHERE v.created_at
        <= toUInt64(toUnixTimestamp(ifNull(a.fs, toDateTime64(toDate(v.fi) + 1, 3, 'UTC')))) + 86400)
SELECT pubkey AS author, unhex(k) AS target, created_at AS t_from, t_to, id AS list, fi AS ins,
       toUInt8(lvl != 'meta') AS tags_known
FROM c ARRAY JOIN arrayPushFront(followed, repeat('0', 64)) AS k
SETTINGS join_use_nulls = 1
