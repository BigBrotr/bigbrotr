-- Where the counts stand: the last count, the first day, and the last month that was counted from nothing. No row: nothing
-- is counted yet.
SELECT max(c.number) AS number, argMax(c.day, c.number) AS day, argMax(c.map, c.number) AS map, argMax(c.removal, c.number) AS removal, argMax(c.sample, c.number) AS sample,
       minIf(c.day, NOT of_open) AS first_day, maxOrNull(if(c.month IS NULL, NULL, c.day)) AS month_day, argMaxOrNull(c.month, c.number) AS month,
       argMax(c.numbers.number, c.number) AS numbers, argMax(of_open, c.number) AS is_open,
       argMax(toUInt64(toUnixTimestamp(c.until)), c.number) AS until, argMax(toUInt64(toUnixTimestamp(c.ended)), c.number) AS ended
FROM (SELECT *, toUnixTimestamp(until) < (toUInt64(day) + 1) * 86400 AS of_open FROM counted) AS c
HAVING count() > 0
