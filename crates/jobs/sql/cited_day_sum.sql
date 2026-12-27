-- The {places} most cited events of the insert day {d} among the targets {p} to {q}, by the different authors of all
-- references and of each kind of them (docs/spec/statistics.md#cited-day), from cited_day_part, whose key gives the
-- targets one after the other. A day that does not fit goes in ranges of targets, and cited_day_places keeps the places
-- of the day. The author of the event itself does not count: id_index names it by 4 bytes of its key, and every key that
-- begins so is taken for it, together one author. An event of a restricted kind counts as one that the record does not
-- hold: these rows go to everybody, and a missing author would say that it is here and whose it is. An event so loses one
-- author at most: only the events whose count is at most one below that of the last place can have a place, and only
-- these are looked up.
INSERT INTO cited_day_slice
WITH counted AS (
  SELECT target, [uniqExact(pk8), uniqExactIf(pk8, bitTest(refs, 0)), uniqExactIf(pk8, bitTest(refs, 1)),
                  uniqExactIf(pk8, bitTest(refs, 2)), uniqExactIf(pk8, bitTest(refs, 3)),
                  uniqExactIf(pk8, bitTest(refs, 4))] AS n,
         groupUniqArray((toFixedString(substring(pk8, 1, 4), 4), refs)) AS signed,
         -- the authors above the floor of the ranking {run}; 0: there is none, and no key is
         groupUniqArrayIf((pk8, refs), pk8 IN (
           SELECT toFixedString(substring(pubkey, 1, 8), 8) FROM rank WHERE run = {run:UInt32} AND below = 0)) AS ranked
  FROM cited_day_part
  WHERE ins = {d:UInt16} AND target BETWEEN unhex({p:String}) AND unhex({q:String}) GROUP BY ins, target),
-- the count of the last place of each kind; a kind with fewer events has none, and the map gives 0
(SELECT mapFromArrays(groupArray(k), groupArray(c))
 FROM (SELECT k, max(c) AS c
       FROM (SELECT k, c, sum(count()) OVER (PARTITION BY k ORDER BY c DESC) AS events
             FROM counted ARRAY JOIN n AS c, arrayEnumerate(n) AS k WHERE c > 0 GROUP BY k, c)
       WHERE events >= {places:UInt64} GROUP BY k)) AS last,
near AS (
  SELECT target, n, signed, ranked FROM counted WHERE arrayExists((c, k) -> c > 0 AND c + 1 >= last[k], n, arrayEnumerate(n))),
-- toFixedString: a comparison of a FixedString with a String drops the zero bytes at its end
own AS (
  SELECT id8, groupUniqArray(pk4) AS keys FROM id_index
  WHERE id8 IN (SELECT toFixedString(substring(target, 1, 8), 8) FROM near) AND restricted = 0
  GROUP BY id8)
SELECT {d:UInt16}, k - 1 AS ref, target, c AS authors,
       length(arrayDistinct(arrayMap(s -> s.1, arrayFilter(s -> bitAnd(s.2, [255, 1, 2, 4, 8, 16][k]) != 0, ranked)))),
       others[2], others[3], others[4], others[5], others[6], {run:UInt32}
FROM (
  SELECT target, arrayFilter(s -> NOT has(own.keys, toFixedString(substring(s.1, 1, 4), 4)), near.ranked) AS ranked,
         arrayReduce('groupBitOr', arrayMap(s -> s.2, arrayFilter(s -> has(own.keys, s.1), signed))) AS mask,
         arrayMap((c, own) -> toUInt64(c - own), n, [mask != 0, bitTest(mask, 0), bitTest(mask, 1), bitTest(mask, 2),
                                                     bitTest(mask, 3), bitTest(mask, 4)]) AS others
  FROM near LEFT JOIN own ON own.id8 = toFixedString(substring(near.target, 1, 8), 8))
ARRAY JOIN others AS c, arrayEnumerate(others) AS k
WHERE c > 0
ORDER BY c DESC, target
LIMIT {places:UInt64} BY k
SETTINGS join_use_nulls = 0, optimize_aggregation_in_order = 1, aggregation_in_order_max_block_bytes = 8000000
