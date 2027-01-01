-- The relays {relays} in their order, each with the events that it {adds} to those before it (`relays_for_most` in mod.rs). What was said
-- of the last full month before is taken away.
INSERT INTO relays_for_most (number, month, place, relay_id, events)
WITH toYYYYMM(toStartOfMonth(toDate({day:UInt16}) + 1) - 1) AS full
SELECT {number:UInt32}, full, place, relay_id, sum(n) AS events
FROM (
  SELECT toUInt16(p - 1) AS place, {relays:Array(UInt32)}[p] AS relay_id, toInt64({adds:Array(UInt64)}[p]) AS n
  FROM (SELECT arrayJoin(arrayEnumerate({relays:Array(UInt32)})) AS p)
  UNION ALL
  SELECT place, relay_id, -events FROM relays_for_most WHERE month = full AND number IN {stand:Array(UInt32)})
GROUP BY place, relay_id HAVING events != 0
