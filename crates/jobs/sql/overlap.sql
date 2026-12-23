-- The events of the month {m} that two relays of the stored set {top} share, each pair both ways, and one row per relay of
-- the set with r1 = r2 and its events (docs/spec/statistics.md#overlap). An event on k relays makes k x k rows, so the
-- blocks are small.
INSERT INTO overlap_next
SELECT p.1 AS r1, {m:UInt32}, p.2 AS r2, count(), {d:UInt16}
FROM (
  SELECT arrayJoin(arrayFlatten(arrayMap(a -> arrayMap(b -> (a, b), rs), rs))) AS p
  FROM (SELECT arrayFilter(r -> r IN {top:Array(UInt32)}, copies.relay) AS rs FROM month_events))
GROUP BY r1, r2
SETTINGS max_block_size = 8192
