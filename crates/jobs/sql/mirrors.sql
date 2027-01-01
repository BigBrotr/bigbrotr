-- The pairs of relays that have nearly the same of the last full month: {mirror} events in common or more, and of each of the two these are
-- 99 in 100 of its own.
WITH
  toYYYYMM(toStartOfMonth(toDate({day:UInt16}) + 1) - 1) AS full,
  has AS (
    SELECT relay_id, sum(events) AS n FROM relay_kind_month
    WHERE month = full AND (number IN {stand:Array(UInt32)} OR number = {number:UInt32}) GROUP BY relay_id)
SELECT c.relay_id, c.other
FROM (
  SELECT relay_id, other, sum(events) AS n FROM events_in_common
  WHERE month = full AND (number IN {stand:Array(UInt32)} OR number = {number:UInt32})
  GROUP BY relay_id, other HAVING n >= {mirror:UInt64}) AS c
INNER JOIN has AS one ON one.relay_id = c.relay_id
INNER JOIN has AS another ON another.relay_id = c.other
WHERE c.n * 100 >= 99 * greatest(one.n, another.n)
ORDER BY c.relay_id, c.other
