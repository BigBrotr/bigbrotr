-- Two relays are mirrors when they have nearly the same of the last full month: {mirror} events in common or more, and of each of the two
-- these are 99 in 100 of its own. Each relay with a mirror that has a lower number, and the lowest of these. So far {mirrors} are
-- known to be mirrors of those in {of}, and count as these.
WITH
  toYYYYMM(toStartOfMonth(toDate({day:UInt16}) + 1) - 1) AS full,
  has AS (
    SELECT relay_id, sum(events) AS n FROM relay_kind_month
    WHERE month = full AND (number IN {stand:Array(UInt32)} OR number = {number:UInt32}) GROUP BY relay_id)
SELECT pair.1 AS mirror,
       min(least(transform(pair.1, {mirrors:Array(UInt32)}, {of:Array(UInt32)}, pair.1),
                 transform(pair.2, {mirrors:Array(UInt32)}, {of:Array(UInt32)}, pair.2))) AS lowest
FROM (
  SELECT relay_id, other, sum(events) AS n FROM events_in_common
  WHERE month = full AND (number IN {stand:Array(UInt32)} OR number = {number:UInt32})
  GROUP BY relay_id, other HAVING n >= {mirror:UInt64}) AS c
INNER JOIN has AS one ON one.relay_id = c.relay_id
INNER JOIN has AS another ON another.relay_id = c.other
ARRAY JOIN [(c.relay_id, c.other), (c.other, c.relay_id)] AS pair
WHERE c.n * 100 >= 99 * greatest(one.n, another.n)
GROUP BY mirror HAVING lowest < mirror ORDER BY mirror
