-- The changes that the record holds of one import, and those of them on the relay `url`. In the order of the key: the
-- groups are never all in memory.
SELECT count(), countIf(relay_url_id IN (SELECT id FROM relay_urls WHERE url = {url:String})) FROM (
  SELECT relay_url_id FROM copy_changes WHERE import_id = {run:UInt16}
  GROUP BY created_at, id, relay_url_id, change_number, with_login
)
SETTINGS optimize_aggregation_in_order = 1
