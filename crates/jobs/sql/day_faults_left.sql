-- The faults among day_faults per insert day of {d1} to {d2}, for one slice {a} to {b} with the ids {i} to {j}
-- (docs/spec/data.md#write-chain): a key whose first change is on the day and that has no body on any day, and a body
-- of the day that has no change on any day and that no restore left without one (prune_kept). The record is read by the
-- keys of the rows.
WITH
  asked AS (
    SELECT created_at, id, has_body, insert_day FROM day_faults
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String}))
SELECT has_body, day, count() AS n
FROM (
  SELECT 0 AS has_body, created_at, id, min(insert_day) AS day FROM copy_changes
  WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
    AND (created_at, id) IN (SELECT created_at, id FROM asked WHERE has_body = 0)
    AND (created_at, id) NOT IN (
      SELECT created_at, id FROM events
      WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
        AND (created_at, id) IN (SELECT created_at, id FROM asked WHERE has_body = 0))
  GROUP BY created_at, id
  UNION ALL
  SELECT 1, created_at, id, insert_day AS day FROM asked
  WHERE has_body = 1
    AND (created_at, id) NOT IN (
      SELECT created_at, id FROM copy_changes
      WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
        AND (created_at, id) IN (SELECT created_at, id FROM asked WHERE has_body = 1))
    AND (insert_day, created_at, id) NOT IN (
      SELECT insert_day, created_at, id FROM prune_kept
      WHERE insert_day BETWEEN {d1:UInt16} AND {d2:UInt16} AND created_at BETWEEN {a:UInt64} AND {b:UInt64}
        AND id BETWEEN unhex({i:String}) AND unhex({j:String})
        AND (created_at, id) IN (SELECT created_at, id FROM asked WHERE has_body = 1)))
WHERE day BETWEEN {d1:UInt16} AND {d2:UInt16}
GROUP BY has_body, day
