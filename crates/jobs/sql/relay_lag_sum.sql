-- The rows of relay_lag from the slices of its step (docs/spec/statistics.md#relay-lag): two slices can have events of
-- one relay, month, bucket and insert day.
INSERT INTO relay_lag_next
SELECT relay, month, b, ins, sum(n) FROM relay_lag_part GROUP BY relay, month, b, ins
