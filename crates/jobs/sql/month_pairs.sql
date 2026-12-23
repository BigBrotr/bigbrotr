-- The (event, relay) pairs per month of created_at, as partition value, with an insert day up to {d}, and those up to
-- the last run of the month: the insert day at its place in {runs}, 0 for a month that {months} lacks
-- (docs/spec/statistics.md#monthly-hold). A pair of a removed month that came again counts: the month got it. No table of
-- the pairs names a NIP or a family, so `names` never changes.
SELECT multiIf(day < '2020-01-01', 0, day >= '2040-01-01', 1, toYYYYMM(day)) AS month,
       sum(n + readded) AS now,
       sumIf(n + readded, ins <= {runs:Array(UInt16)}[indexOf({months:Array(UInt32)}, month)]) AS at_run,
       toUInt64(0) AS names
FROM relay_day FINAL
WHERE ins <= {d:UInt16}
GROUP BY month
ORDER BY month
