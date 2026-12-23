-- The asked_at months that a prune action removed from samples, as far as id_checks still counts them. One that removes
-- samples alone writes no row of prune_log (docs/spec/data.md#prune), so the rows say it: samples no longer has the first
-- insert day that id_checks has of the month. What came after the removal is of a later day.
SELECT month
FROM (SELECT month, min(ins) AS first FROM id_checks GROUP BY month) AS counted
LEFT JOIN (SELECT toUInt32(_partition_id) AS month, min(ins) AS first FROM samples GROUP BY month) AS held USING (month)
WHERE held.first = 0 OR held.first > counted.first
ORDER BY month
