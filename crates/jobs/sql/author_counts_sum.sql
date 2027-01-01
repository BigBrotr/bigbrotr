-- The rows of author_counts from those of the slices (docs/spec/statistics.md#parts): the counts of one key and insert
-- day in two slices are one row, with the earliest created_at.
INSERT INTO author_counts_next
SELECT pubkey, insert_day, min(first_ca), sum(posts), sum(replies), sum(reactions_recd), sum(reports_recd), sum(reports_sent)
FROM author_counts_part GROUP BY pubkey, insert_day
-- In the order of the key the statement holds no author, and its memory is that of its blocks.
SETTINGS optimize_aggregation_in_order = 1, aggregation_in_order_max_block_bytes = 1000000,
         min_insert_block_size_rows = 262144, min_insert_block_size_bytes = 8388608
