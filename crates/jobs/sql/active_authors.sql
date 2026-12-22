-- The authors active in each {period} (day, week or month) that the insert days {d1} to {d2} touch
-- (docs/spec/statistics.md#author-day), from author_day, for the days of day_new. A week starts on Monday.
INSERT INTO active_authors_next
SELECT {period:String}, toDate(dateTrunc({period:String}, day)) AS start, uniqExact(pk8), {d2:UInt16}
FROM author_day
WHERE toDate(dateTrunc({period:String}, day)) IN (
  SELECT toDate(dateTrunc({period:String}, toDate(toDateTime(least(created_at, 4294967295)))))
  FROM day_new WHERE readded = 0 AND kind != 1059)
GROUP BY start
