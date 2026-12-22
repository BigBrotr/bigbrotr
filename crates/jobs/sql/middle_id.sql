-- The lowest and the middle one of the ids {i} to {j} that a record table holds at the second {a}, on the insert days
-- {d1} to {d2} (docs/spec/statistics.md#slice-cut). With n ids, half of n, rounded up, are below the middle one. One id
-- has no middle, and no id has no lowest one.
WITH ids AS (
  SELECT DISTINCT id FROM (
    SELECT id FROM sightings
    WHERE created_at = {a:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
      AND ins BETWEEN {d1:UInt16} AND {d2:UInt16}
    UNION ALL
    SELECT id FROM events
    WHERE created_at = {a:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
      AND ins BETWEEN {d1:UInt16} AND {d2:UInt16}))
SELECT (SELECT id FROM ids ORDER BY id LIMIT 1) AS lowest,
       (SELECT id FROM ids ORDER BY id LIMIT 1 OFFSET 0.5) AS middle
