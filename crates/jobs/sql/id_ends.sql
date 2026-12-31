-- The lowest and the highest of the ids {i} to {j} that the table {tbl} holds at the second {a}, on the insert days
-- {d1} to {d2} of its column {day} (docs/spec/statistics.md#slice-cut); no row with no such id. Not the middle one: a query that holds
-- every id of the second may not fit where the slice did not.
SELECT min(id) AS least, max(id) AS most
FROM {tbl:Identifier}
WHERE created_at = {a:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
  AND {day:Identifier} BETWEEN {d1:UInt16} AND {d2:UInt16}
HAVING count() > 0
