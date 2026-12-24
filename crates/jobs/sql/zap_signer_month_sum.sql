-- The rows of zap_signer_month from the parts of its step (docs/spec/statistics.md#parts): two parts can have receipts
-- of one month, signer and insert day.
INSERT INTO zap_signer_month_next
SELECT month, signer, ins, sum(receipts), sum(invalid), sum(repeated), sum(implausible), sum(self_n), sum(recv_n),
       sum(unknown)
FROM zap_signer_month_part
GROUP BY month, signer, ins
SETTINGS optimize_aggregation_in_order = 1
