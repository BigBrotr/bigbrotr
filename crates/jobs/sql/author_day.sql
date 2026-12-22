-- The authors of each day of created_at (docs/spec/statistics.md#author-day), from day_new. A kind 1059 event makes no
-- author active.
INSERT INTO author_day_next
SELECT toDate(toDateTime(least(created_at, 4294967295))) AS day, toFixedString(substring(pubkey, 1, 8), 8) AS pk8
FROM day_new
WHERE readded = 0 AND kind != 1059
GROUP BY day, pk8
