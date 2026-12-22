-- The new (event, relay) pairs per relay, day of created_at and insert day (docs/spec/statistics.md#relay-day), from
-- day_pairs. A pair of a removed month that came again counts in readded alone.
INSERT INTO relay_day_next
SELECT relay, toDate(toDateTime(least(created_at, 4294967295))) AS day, mi, countIf(readded = 0), countIf(readded = 1)
FROM day_pairs
WHERE mi BETWEEN {d1:UInt16} AND {d2:UInt16}
GROUP BY relay, day, mi
