-- The events of the month {m} that two relays of the stored set {top} share, each pair both ways, and one row per relay
-- of the set with r1 = r2 and its events (docs/spec/statistics.md#overlap). An event on k relays has k x k pairs: the two
-- joins give them in blocks of at most 8,192, each with the relays of its event, so the memory does not follow the pairs.
INSERT INTO overlap_next
SELECT r1, {m:UInt32}, r2, count(), {d:UInt16}
FROM (
  SELECT rs, r1
  FROM (SELECT arrayFilter(r -> r IN {top:Array(UInt32)}, copies.relay) AS rs FROM month_events)
  ARRAY JOIN rs AS r1)
ARRAY JOIN rs AS r2
GROUP BY r1, r2
SETTINGS max_block_size = 8192
