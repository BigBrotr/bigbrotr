-- The new zap receipts of the insert days {d1} to {d2} per month of created_at and per key that signed them
-- (docs/spec/statistics.md#zap-month), from day_new, for the created_at {a} to {b} and the ids {i} to {j}, into
-- zap_signer_month_part. Each receipt is in one count, by the classes of zap_month; one stored at meta has no tags, and
-- what it states is not known.
INSERT INTO zap_signer_month_slice
WITH receipts AS (
  SELECT toYYYYMM(toDateTime(least(created_at, 4294967295))) AS month, pubkey, fi, created_at,
         toFixedString(substring(id, 1, 8), 8) AS id8, receipt
  FROM day_new
  WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
    AND kind = 9735 AND fi BETWEEN {d1:UInt16} AND {d2:UInt16} AND readded = 0)
SELECT month, pubkey, fi,
       countIf(class = 'counts'), countIf(class = 'invalid'), countIf(class = 'repeated'),
       countIf(class = 'implausible'), countIf(class = 'self'), countIf(class = 'receiver_signed'), countIf(class = 'unknown')
FROM (
  SELECT month, pubkey, fi,
         multiIf(empty(receipt), 'unknown',
                 receipt[1].class = 'invalid' OR (receipt[1].invoice, fi, created_at, id8) IN (
                   SELECT invoice, kept.1, kept.2, kept.3 FROM (
                     SELECT invoice, min(first) AS kept FROM zap_invoice
                     WHERE invoice IN (SELECT r.invoice FROM receipts ARRAY JOIN receipt AS r WHERE r.class != 'invalid')
                     GROUP BY invoice)),
                 toString(receipt[1].class), 'repeated') AS class
  FROM receipts)
GROUP BY month, pubkey, fi
SETTINGS optimize_aggregation_in_order = 1
