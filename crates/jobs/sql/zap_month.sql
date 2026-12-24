-- The new zap receipts of the insert days {d1} to {d2} per month of created_at and per key or event that they name,
-- each class apart (docs/spec/statistics.md#zap-month), from day_new, for the created_at {a} to {b} and the ids {i} to
-- {j}, into zap_month_part. A valid receipt that is not the one of its invoice in zap_invoice is repeated, whatever its
-- class: this holds for any later day of zap_invoice too, because the insert day comes first in its order.
INSERT INTO zap_month_slice
WITH receipts AS (
  SELECT toYYYYMM(toDateTime(least(created_at, 4294967295))) AS month, fi, created_at,
         toFixedString(substring(id, 1, 8), 8) AS id8, r
  FROM day_new
  ARRAY JOIN receipt AS r
  WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
    AND kind = 9735 AND fi BETWEEN {d1:UInt16} AND {d2:UInt16} AND readded = 0)
SELECT month, t.target_type, t.target, fi,
       countIf(class = 'counts'), sumIf(r.msat, class = 'counts'), groupArrayIf(r.msat, class = 'counts'),
       countIf(class = 'invalid'), countIf(class = 'repeated'), countIf(class = 'implausible'),
       countIf(class = 'self'), sumIf(r.msat, class = 'self'),
       countIf(class = 'receiver_signed'), sumIf(r.msat, class = 'receiver_signed')
FROM (
  SELECT month, fi, r,
         if(r.class = 'invalid' OR (r.invoice, fi, created_at, id8) IN (
              SELECT invoice, kept.1, kept.2, kept.3 FROM (
                SELECT invoice, min(first) AS kept FROM zap_invoice
                WHERE invoice IN (SELECT r.invoice FROM receipts WHERE r.class != 'invalid') GROUP BY invoice)),
            toString(r.class), 'repeated') AS class
  FROM receipts)
ARRAY JOIN r.targets AS t
GROUP BY month, t.target_type, t.target, fi
SETTINGS optimize_aggregation_in_order = 1
