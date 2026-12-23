-- The new events per month of created_at, kind and insert day, by three properties of the event
-- (docs/spec/statistics.md#facet-month), from day_new: size, the number of bits of its content bytes; hour, the hour of
-- the week of created_at, 0 = Monday 00:00 UTC; level, its storage level. An event of a removed month that came again is
-- in no row.
INSERT INTO facet_month_next
SELECT f.1 AS facet,
       multiIf(created_at < 1577836800, toDate('1970-01-01'), created_at >= 2208988800, toDate('2040-01-01'),
               toStartOfMonth(toDateTime(created_at, 'UTC'))) AS month,
       kind, f.2 AS value, fi, count()
FROM day_new
ARRAY JOIN [
  ('size', toString(if(content_len = 0, 0, toUInt8(floor(log2(content_len))) + 1))),
  ('hour', toString((toDayOfWeek(toDateTime(least(created_at, 4294967295), 'UTC')) - 1) * 24
                    + toHour(toDateTime(least(created_at, 4294967295), 'UTC')))),
  ('level', toString(level))] AS f
WHERE readded = 0
GROUP BY facet, month, kind, value, fi
