-- The new (event, relay) pairs per relay, month of created_at, kind and insert day
-- (docs/spec/statistics.md#relay-kind-month), from day_pairs.
INSERT INTO relay_kind_month_next
SELECT relay, toYYYYMM(toDateTime(least(created_at, 4294967295))) AS month, kind, mi, count()
FROM day_pairs
WHERE mi BETWEEN {d1:UInt16} AND {d2:UInt16} AND readded = 0
GROUP BY relay, month, kind, mi
