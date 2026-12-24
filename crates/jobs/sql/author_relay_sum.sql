-- The rows of author_relay from the months of a rebuild (docs/spec/statistics.md#rebuild, step 4): the pairs of one
-- author, relay and insert day in two months of created_at are one row.
INSERT INTO author_relay_next
SELECT pk8, relay, ins, restricted, sum(n) FROM author_relay_part GROUP BY pk8, relay, ins, restricted
SETTINGS optimize_aggregation_in_order = 1
