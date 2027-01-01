-- The first month of days that ended more than {days} days before the last count and has more than one number: its numbers, and
-- its last day. They become one number, with the state of that day.
SELECT groupArray(n.1) AS numbers, max(n.2) AS day
FROM (SELECT arrayJoin(c.numbers) AS n, c.day AS last FROM (SELECT * FROM counted ORDER BY number DESC LIMIT 1) AS c)
WHERE toLastDayOfMonth(toDate(n.2)) + {days:UInt16} < toDate(last)
GROUP BY toStartOfMonth(toDate(n.2)) AS month HAVING count() > 1 ORDER BY month LIMIT 1
