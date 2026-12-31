-- The rows of the table {tbl} with a `created_at` of {a} to {b}, on the insert days {d1} to {d2}: their first second, one
-- about in their middle, their last one, and their number (docs/spec/statistics.md#slice-cut); no row with none. The middle
-- is that of a sample of 1,001 rows: a query that holds the second of every row may not fit where the slice did not.
SELECT min(created_at) AS first, arraySort(groupArraySample(1001)(created_at))[intDiv(least(count(), 1001) + 1, 2)] AS middle,
       max(created_at) AS last, count() AS n
FROM {tbl:Identifier}
WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND ins BETWEEN {d1:UInt16} AND {d2:UInt16}
HAVING n > 0
