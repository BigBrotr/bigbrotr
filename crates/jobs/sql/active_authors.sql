-- The authors active in each {period} (day, week or month) that the insert days {d1} to {d2} touch
-- (docs/spec/statistics.md#author-day), from author_day, for the days of day_new. {every}: in each period of
-- author_day, as a rebuild counts them; it leaves out the days of the months {without}. A week starts on Monday. The
-- order of the key gives one period after the other, so the statement holds the authors of one, not those of every
-- period that the days touch.
INSERT INTO active_authors_next
SELECT {period:String}, toDate(dateTrunc({period:String}, day)) AS start, uniqExact(pk8), {d2:UInt16}
FROM author_day
WHERE ({every:Bool} OR toDate(dateTrunc({period:String}, day)) IN (
    SELECT toDate(dateTrunc({period:String}, toDate(toDateTime(least(created_at, 4294967295)))))
    FROM day_new WHERE readded = 0 AND kind NOT IN one_time_kinds))
  AND NOT has({without:Array(UInt32)}, multiIf(day < '2020-01-01', 0, day >= '2040-01-01', 1, toYYYYMM(day)))
GROUP BY start
SETTINGS optimize_aggregation_in_order = 1, aggregation_in_order_max_block_bytes = 1000000
