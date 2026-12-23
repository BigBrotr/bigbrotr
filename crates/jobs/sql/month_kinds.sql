-- The events of the month {m} per kind, with an insert day up to {d} and no kind 1059, from kind_day
-- (docs/spec/statistics.md#author-volume-month): the ranges of kinds of step 1 are packed from them.
SELECT kind, sum(n + readded) AS events FROM kind_day FINAL
WHERE toYYYYMM(day) = {m:UInt32} AND ins <= {d:UInt16} AND kind != 1059
GROUP BY kind
ORDER BY kind
