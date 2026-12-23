-- The sightings that the record holds for one import, and those of them on the relay `url`. In the order of the key: the
-- groups are never all in memory.
SELECT count(), countIf(relay IN (SELECT id FROM relays WHERE url = {url:String})) FROM (
  SELECT relay FROM sightings WHERE src = {src:UInt16}
  GROUP BY created_at, id, relay, method
)
SETTINGS optimize_aggregation_in_order = 1
