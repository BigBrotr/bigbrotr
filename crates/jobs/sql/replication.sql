-- The events per number of canonical relays seen holding them, month of created_at and kind
-- (docs/spec/statistics.md#replication), from day_events: each row moves its event from the bucket of the relays before
-- the insert day x to that of the relays after it. A bucket that got as many events as it lost has no row.
INSERT INTO replication_next
SELECT toYYYYMM(toDateTime(least(created_at, 4294967295))) AS month, kind, b.1 AS k, x, sum(b.2)
FROM day_events
ARRAY JOIN arrayFilter(b -> b.1 > 0, [(k_before, toInt64(-1)), (k_after, toInt64(1))]) AS b
GROUP BY month, kind, k, x
HAVING sum(b.2) != 0
