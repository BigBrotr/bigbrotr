-- The {places} most cited events of the insert day {d}, by the different authors of all references and of each kind of
-- them (docs/spec/statistics.md#cited-day), from cited_day_part. The author of the event itself does not count: id_index
-- names it by 4 bytes of its key, so a key that begins with the same bytes counts as this author, and the two together are
-- one. An event so loses one author at most: only the events whose count is at most one below that of the last place can
-- have a place, and only these are looked up. toFixedString: a comparison of a FixedString with a String drops the zero
-- bytes at its end.
INSERT INTO cited_day_next
WITH refs AS (
  SELECT target, pk8, groupBitOr(refs) AS mask FROM cited_day_part WHERE ins = {d:UInt16} GROUP BY target, pk8),
counted AS (
  SELECT target, [count(), countIf(bitTest(mask, 0)), countIf(bitTest(mask, 1)), countIf(bitTest(mask, 2)),
                  countIf(bitTest(mask, 3)), countIf(bitTest(mask, 4))] AS n
  FROM refs GROUP BY target),
(SELECT mapFromArrays(groupArray(k), groupArray(least))
 FROM (SELECT k, min(c) - 1 AS least
       FROM (SELECT c, k FROM counted ARRAY JOIN n AS c, arrayEnumerate(n) AS k WHERE c > 0
             ORDER BY c DESC LIMIT {places:UInt64} BY k)
       GROUP BY k)) AS least,
near AS (SELECT target, n FROM counted WHERE arrayExists((c, k) -> c > 0 AND c >= least[k], n, arrayEnumerate(n))),
own AS (
  SELECT r.target AS target, groupBitOr(r.mask) AS mask FROM refs AS r
  INNER JOIN (SELECT DISTINCT id8, pk4 FROM id_index
              WHERE id8 IN (SELECT toFixedString(substring(target, 1, 8), 8) FROM near)) AS i
          ON i.id8 = toFixedString(substring(r.target, 1, 8), 8) AND i.pk4 = toFixedString(substring(r.pk8, 1, 4), 4)
  WHERE r.target IN (SELECT target FROM near)
  GROUP BY r.target)
SELECT {d:UInt16}, k - 1 AS ref, target, c AS authors, others[2], others[3], others[4], others[5], others[6]
FROM (
  SELECT near.target AS target,
         arrayMap((c, o) -> toUInt64(c - o), near.n,
                  [own.mask != 0, bitTest(own.mask, 0), bitTest(own.mask, 1), bitTest(own.mask, 2),
                   bitTest(own.mask, 3), bitTest(own.mask, 4)]) AS others
  FROM near LEFT JOIN own ON own.target = near.target)
ARRAY JOIN others AS c, arrayEnumerate(others) AS k
WHERE c > 0
ORDER BY c DESC, target
LIMIT {places:UInt64} BY k
SETTINGS join_use_nulls = 0
