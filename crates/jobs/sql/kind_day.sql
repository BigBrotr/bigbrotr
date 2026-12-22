-- The new events per day of created_at, kind and insert day (docs/spec/statistics.md#kind-day), from day_new. An event
-- of a removed month that came again counts in readded alone.
INSERT INTO kind_day_next
SELECT toDate(toDateTime(least(created_at, 4294967295))) AS day, kind, fi,
       countIf(readded = 0), sumIf(content_len, readded = 0), countIf(readded = 1)
FROM day_new
GROUP BY day, kind, fi
