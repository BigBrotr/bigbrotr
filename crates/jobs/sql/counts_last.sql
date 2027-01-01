-- Where the counts stand: the last count, the first day, and the last month that was counted from nothing. No row: nothing
-- is counted yet.
SELECT max(c.number) AS number, argMax(c.day, c.number) AS day, argMax(c.map, c.number) AS map, argMax(c.removal, c.number) AS removal,
       min(c.day) AS first_day, maxOrNull(if(c.month IS NULL, NULL, c.day)) AS month_day, argMaxOrNull(c.month, c.number) AS month
FROM counted AS c
HAVING count() > 0
