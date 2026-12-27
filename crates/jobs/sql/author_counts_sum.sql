-- The rows of author_counts from those of the slices (docs/spec/statistics.md#parts): the counts of one key and insert
-- day in two slices are one row, with the earliest created_at.
INSERT INTO author_counts_next
SELECT pubkey, ins, min(first_ca), sum(posts), sum(replies), sum(reactions_recd), sum(reports_recd), sum(reports_sent)
FROM author_counts_part GROUP BY pubkey, ins
SETTINGS optimize_aggregation_in_order = 1
