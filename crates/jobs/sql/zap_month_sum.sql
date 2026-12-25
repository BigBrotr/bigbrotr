-- The rows of zap_month from the parts of its step (docs/spec/statistics.md#parts): two parts can have receipts of one
-- month, target and insert day. The amounts are sorted, so a day run again and a rebuild write the same row. The blocks
-- are bounded as those of a slice, because this statement is not cut: with those of the engine 5 M receipts took
-- 1.28 GiB, with these 391 MiB (measured).
INSERT INTO zap_month_next
SELECT month, target_type, target, ins, sum(receipts), sum(msat), arraySort(groupArrayArray(amounts)), sum(invalid),
       sum(repeated), sum(implausible), sum(self_n), sum(self_msat), sum(recv_n), sum(recv_msat)
FROM zap_month_part
GROUP BY month, target_type, target, ins
SETTINGS optimize_aggregation_in_order = 1, aggregation_in_order_max_block_bytes = 8000000,
         min_insert_block_size_rows = 262144, min_insert_block_size_bytes = 33554432
