-- The rows of relay_first from the slices of its step (docs/spec/statistics.md#relay-first): two slices can have events of
-- one relay, month and insert day.
INSERT INTO relay_first_next
SELECT relay, month, declared, ins, sum(arrived_first), sum(arrived_live) FROM relay_first_part
GROUP BY relay, month, declared, ins
