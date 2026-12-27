-- Every sighting of the events of moved_part, for one slice {a} to {b} of created_at with the ids {i} to {j}
-- (docs/spec/statistics.md#moved), so that both counts of these events read few rows.
INSERT INTO sightings_slice
SELECT * FROM sightings
WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
  AND (created_at, id) IN (
    SELECT created_at, id FROM moved_part
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String}))
