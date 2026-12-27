-- The rows of sightings of the addresses of map_part per month of created_at, as partition value
-- (docs/spec/statistics.md#moved).
SELECT multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1,
               toYYYYMM(toDateTime(least(created_at, 4294967295)))) AS month, count()
FROM sightings WHERE relay IN (SELECT relay FROM map_part)
GROUP BY month
