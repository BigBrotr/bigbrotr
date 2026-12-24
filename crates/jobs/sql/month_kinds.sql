-- The events of the month {m} per kind, with an insert day up to {d} and no kind of one-time keys, from kind_day
-- (docs/spec/statistics.md#author-volume-month): the ranges of kinds of step 1 are packed from them.
SELECT kind, sum(n + readded) AS events FROM kind_day FINAL
WHERE toYYYYMM(day) = {m:UInt32} AND ins <= {d:UInt16} AND kind NOT IN one_time_kinds
GROUP BY kind
ORDER BY kind
