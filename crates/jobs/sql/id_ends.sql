-- The lowest and the highest of the ids {i} to {j} that a record table holds at the second {a}, on the insert days {d1}
-- to {d2} (docs/spec/statistics.md#slice-cut). Not the middle one: a query that sorts or groups the ids of a second does
-- not fit where the slice did not.
SELECT min(id) AS least, max(id) AS most FROM (
  SELECT id FROM sightings
  WHERE created_at = {a:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
    AND ins BETWEEN {d1:UInt16} AND {d2:UInt16}
  UNION ALL
  SELECT id FROM events
  WHERE created_at = {a:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
    AND ins BETWEEN {d1:UInt16} AND {d2:UInt16})
