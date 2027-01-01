-- The relay URLs with a secret path that the files of a folder name: those of its `relays` file with their canonical
-- ones.
SELECT uniqExact(id) FROM relay_urls
WHERE secret_path = 1 AND id IN (
  SELECT arrayJoin([id, dictGetOrDefault('relay_of_url_now', 'relay_id', toUInt64(id), id)]) FROM relay_urls
  WHERE toUInt16(toDate(discovered_at, 'UTC')) <= {as_of:UInt16}
    AND ({relay:UInt32} = 0 OR dictGetOrDefault('relay_of_url_now', 'relay_id', toUInt64(id), id) = {relay:UInt32}))
