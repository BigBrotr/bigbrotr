-- The changes that the record holds of one import, and those of them on the relay `url`. In the order of the key: the
-- groups are never all in memory.
SELECT count(), countIf(relay IN (SELECT id FROM relays WHERE url = {url:String})) FROM (
  SELECT relay FROM presence_changes WHERE import_id = {run:UInt16}
  GROUP BY created_at, id, relay, seq, access
)
SETTINGS optimize_aggregation_in_order = 1
