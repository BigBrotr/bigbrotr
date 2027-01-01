-- On how many relays an event of the last full month is (sampled.sql), when mirrors count as one: {mirrors} are relays that have
-- nearly the same as the one in {of} (`mirrors` in mod.rs). What was said of that month before is taken away.
INSERT INTO copies_apart (number, month, copies, events)
WITH toYYYYMM(toStartOfMonth(toDate({day:UInt16}) + 1) - 1) AS full
SELECT {number:UInt32}, full, copies, sum(n) AS events
FROM (
  SELECT toUInt32(arrayUniq(arrayMap(r -> transform(r, {mirrors:Array(UInt32)}, {of:Array(UInt32)}, r), relays))) AS copies, toInt64(count()) AS n
  FROM sampled WHERE number = {number:UInt32} AND month = full GROUP BY copies
  UNION ALL
  SELECT copies, -events FROM copies_apart WHERE month = full AND number IN {stand:Array(UInt32)})
GROUP BY copies HAVING events != 0
