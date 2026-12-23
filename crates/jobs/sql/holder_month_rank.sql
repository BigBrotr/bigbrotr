-- The relays with an event of the month {m}, each with its place by its events up to the insert day {d}, 1 = the most, a
-- tie to the lower id (docs/spec/statistics.md#holder-month): the rank rows of holder_month, which its slices read.
INSERT INTO holder_month_next
SELECT {m:Date}, 'rank', toString(relay), toUInt32(row_number() OVER (ORDER BY events DESC, relay)), events, 0, 0,
       {d:UInt16}
FROM (
  SELECT relay, sum(n) AS events
  FROM relay_day FINAL
  WHERE toStartOfMonth(day) = {m:Date} AND ins <= {d:UInt16}
  GROUP BY relay
  HAVING events > 0)
