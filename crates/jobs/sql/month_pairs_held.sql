-- As month_pairs, for a table that counts the pairs after the removals: the second input are the pairs of the last run
-- and as many more as the audits found gone from the day after it up to {d} (docs/spec/statistics.md#monthly-hold).
SELECT p.month AS month, [(p.now, p.at_run), (p.at_run + r.removed, p.at_run)] AS inputs, toUInt64(0) AS names
FROM (
  SELECT multiIf(day < '2020-01-01', 0, day >= '2040-01-01', 1, toYYYYMM(day)) AS month, sum(n + readded) AS now,
         sumIf(n + readded, ins <= {runs:Array(UInt16)}[indexOf({months:Array(UInt32)}, month)]) AS at_run
  FROM relay_day FINAL
  WHERE ins <= {d:UInt16}
  GROUP BY month) AS p
LEFT JOIN (
  SELECT multiIf(w_month < 202001, 0, w_month >= 204001, 1, w_month) AS month,
         sumIf(retention + superseded + deleted + expired + unexplained,
               ins > {runs:Array(UInt16)}[indexOf({months:Array(UInt32)}, month)]) AS removed
  FROM relay_removal_month FINAL
  WHERE ins <= {d:UInt16}
  GROUP BY month) AS r ON r.month = p.month
ORDER BY month
SETTINGS join_use_nulls = 0
