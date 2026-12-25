-- The history sessions of each insert day {d1} to {d2} that has one: the ranges of days of coverage_span.sql and
-- coverage_month.sql (docs/spec/statistics.md#coverage).
SELECT ins, count() FROM sessions
WHERE ins BETWEEN {d1:UInt16} AND {d2:UInt16} AND method IN ('req', 'neg') AND status != 'open'
GROUP BY ins ORDER BY ins
