-- The rows of author_relay from those of the slices (docs/spec/statistics.md#parts): the pairs of one author, relay and
-- insert day in two slices are one row.
INSERT INTO author_relay_next
SELECT pk8, relay, ins, restricted, sum(n) FROM author_relay_part GROUP BY pk8, relay, ins, restricted
SETTINGS optimize_aggregation_in_order = 1
