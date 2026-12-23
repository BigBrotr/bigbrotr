-- The rows of arrival_spread from the slices of its step (docs/spec/statistics.md#arrival-spread): two slices can have
-- events of one month, kind, band, bucket and insert day.
INSERT INTO arrival_spread_next
SELECT month, kind, kb, b, ins, sum(n) FROM arrival_spread_part GROUP BY month, kind, kb, b, ins
