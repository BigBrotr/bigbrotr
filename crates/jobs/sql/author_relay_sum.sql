-- The rows of author_relay from those of the slices (docs/spec/statistics.md#parts): the pairs of one author, relay and
-- insert day in two slices are one row.
INSERT INTO author_relay_next
SELECT pk8, relay, ins, restricted, sum(n) FROM author_relay_part GROUP BY pk8, relay, ins, restricted
-- In the order of the key the statement holds no author, and its memory is that of its blocks.
SETTINGS optimize_aggregation_in_order = 1, aggregation_in_order_max_block_bytes = 1000000,
         min_insert_block_size_rows = 262144, min_insert_block_size_bytes = 8388608
