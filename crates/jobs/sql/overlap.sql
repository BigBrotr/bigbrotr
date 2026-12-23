-- The events that two relays of the stored set {top} share, each pair both ways, and one row per relay of the set with
-- r1 = r2 and its events, for one slice {a} to {b} of the month {m} with the ids {i} to {j}
-- (docs/spec/statistics.md#overlap). The pairs come from one array of relays per event: a join of the pairs with
-- themselves holds every pair of the slice. An event on k relays makes k x k rows, so the blocks are small.
INSERT INTO overlap_slice
SELECT p.1 AS r1, {m:UInt32}, p.2 AS r2, count(), {d:UInt16}
FROM (
  SELECT arrayJoin(arrayFlatten(arrayMap(a -> arrayMap(b -> (a, b), rs), rs))) AS p
  FROM (
    SELECT groupUniqArray(dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS canon) AS rs
    FROM sightings
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
      AND ins <= {d:UInt16}
      AND relay NOT IN (SELECT id FROM relays WHERE network = 'import')
      AND canon IN {top:Array(UInt32)}
    GROUP BY created_at, id))
GROUP BY r1, r2
SETTINGS optimize_aggregation_in_order = 1, max_block_size = 8192
