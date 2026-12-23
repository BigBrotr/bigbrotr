-- The asked_at months that a prune action removed from samples, as far as id_checks still counts them, and how many of its
-- rows samples cannot give again. A prune that removes samples alone writes no row of prune_log (docs/spec/data.md#prune),
-- so the rows say it: they are of an insert day before the first one that samples has of the month. What came after the
-- removal is of a later day.
SELECT month, countIf(held.first = 0 OR ins < held.first) AS lost
FROM id_checks AS counted FINAL
LEFT JOIN (SELECT toUInt32(_partition_id) AS month, min(ins) AS first FROM samples GROUP BY month) AS held USING (month)
GROUP BY month
HAVING lost > 0
ORDER BY month
