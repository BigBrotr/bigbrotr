-- The events that the count {number} has to look at, one row for each reason: a copy changed on the insert days {from} to {day}, or a
-- removal took one since the last count, or the relay map now gives a URL with a copy to another relay. {from} = 0 and the
-- time {a} to {b} of a month: every event of the month. What was removed with its whole partition nobody can count again, so
-- its numbers stand as they are; the profiles and lists of such a month are in a partition of their own and go on.
INSERT INTO touched (number, created_at, id8)
WITH
  moved AS (
    SELECT relay_url_id FROM relay_of_url GROUP BY relay_url_id
    HAVING (argMaxIf(relay_id, version, version <= {map:UInt32}) AS now) != 0
       AND now != if((argMaxIf(relay_id, version, version <= {map_before:UInt32}) AS before) = 0, relay_url_id, before))
SELECT {number:UInt32}, created_at, substring(id, 1, 8)
FROM (
  SELECT created_at, id, _partition_id AS part FROM copy_changes WHERE insert_day BETWEEN {from:UInt16} AND {day:UInt16}
  UNION ALL
  SELECT created_at, id, _partition_id FROM copy_changes WHERE insert_day < {from:UInt16} AND relay_url_id IN (moved)
  UNION ALL
  SELECT created_at, id, _partition_id FROM removed_copies WHERE insert_day < {from:UInt16} AND removal > {removal_before:UInt64} AND removal <= {removal:UInt64})
WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64}
  AND toUInt32(part) NOT IN {closed:Array(UInt32)}
