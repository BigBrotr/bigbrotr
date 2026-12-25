-- The asked_at months whose rows of id_checks a removal copied into the record, and which samples lost since: it holds
-- no row of an insert day that the copy counts (docs/spec/data.md#prune-stats). A stop between the copy and the drop leaves
-- a copy of a month that samples still has.
SELECT month
FROM (SELECT month, argMax(done, at) AS last FROM prune_stats WHERE tbl = 'id_checks' AND row = '' GROUP BY month) AS copy
LEFT JOIN (SELECT toUInt32(_partition_id) AS month, min(ins) AS first FROM samples GROUP BY month) AS held USING (month)
WHERE held.first = 0 OR held.first > copy.last
ORDER BY month
