-- The events that the count {number} has to look at, one row for each reason: a copy changed on the insert days {from} to {day}, or a
-- removal took one since the last count, or the relay map now gives a URL with a copy to another relay. {from} = 0 and the
-- time {a} to {b} of a month: every event of the month. What was removed with its whole partition nobody can count again, so
-- its numbers stand as they are; the profiles and lists of such a month are in a partition of their own and go on. So do those of
-- what the rule of what is kept took ({taken}): with a wider rule it comes in again, and was counted.
INSERT INTO touched (number, created_at, id8)
WITH
  moved AS (
    SELECT relay_url_id FROM relay_of_url GROUP BY relay_url_id
    HAVING (argMaxIf(relay_id, version, version <= {map:UInt32}) AS now) != 0
       AND now != if((argMaxIf(relay_id, version, version <= {map_before:UInt32}) AS before) = 0, relay_url_id, before))
SELECT {number:UInt32}, created_at, toFixedString(substring(id, 1, 8), 8)
FROM (
  SELECT created_at, id, kind, _partition_id AS part FROM copy_changes WHERE insert_day BETWEEN {from:UInt16} AND {day:UInt16}
  UNION ALL
  SELECT created_at, id, kind, _partition_id FROM copy_changes WHERE insert_day < {from:UInt16} AND relay_url_id IN (moved)
  UNION ALL
  SELECT created_at, id, kind, _partition_id FROM removed_copies WHERE insert_day < {from:UInt16} AND removal > {removal_before:UInt64} AND removal <= {removal:UInt64})
WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64}
  AND toUInt32(part) NOT IN {closed:Array(UInt32)}
  AND NOT arrayExists(t -> created_at >= t.1 AND created_at < t.2 AND arrayExists(k -> kind BETWEEN k.1 AND k.2, t.3),
                      CAST({taken:String}, 'Array(Tuple(UInt64, UInt64, Array(Tuple(UInt16, UInt16))))'))
