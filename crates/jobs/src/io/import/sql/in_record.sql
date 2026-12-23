-- The sightings that the record holds for one import, in the order of the key: the groups are never all in memory.
SELECT count() FROM (
  SELECT 1 FROM sightings WHERE src = {src:UInt16}
  GROUP BY created_at, id, relay, method
)
SETTINGS optimize_aggregation_in_order = 1
