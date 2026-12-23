-- What the insert days {d1} to {d2} brought, per month of created_at (docs/spec/statistics.md#seen-day): the new events
-- and their content bytes, from day_new, and the new (event, relay) pairs, from day_pairs. An event or a pair of a
-- removed month that came again is in no row.
INSERT INTO seen_day_next
SELECT ins,
       multiIf(created_at < 1577836800, toDate('1970-01-01'), created_at >= 2208988800, toDate('2040-01-01'),
               toStartOfMonth(toDateTime(created_at, 'UTC'))) AS month,
       sum(events), sum(content_len), sum(pairs)
FROM (
  SELECT fi AS ins, created_at, 1 AS events, content_len, 0 AS pairs
  FROM day_new
  WHERE readded = 0
  UNION ALL
  SELECT mi, created_at, 0, 0, 1
  FROM day_pairs
  WHERE mi BETWEEN {d1:UInt16} AND {d2:UInt16} AND readded = 0)
GROUP BY ins, month
