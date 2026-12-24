-- The relay URLs with a secret path that the files of a folder name: those of its `relays` file with their canonical
-- ones, and those of the statistics files, which are of the whole installation.
SELECT uniqExact(id) FROM relays
WHERE secret_path = 1 AND id IN (
  SELECT arrayJoin([id, dictGetOrDefault('canon', 'canonical', toUInt64(id), id)]) FROM relays
  WHERE toUInt16(toDate(discovered_at, 'UTC')) <= {as_of:UInt16}
    AND ({relay:UInt32} = 0 OR dictGetOrDefault('canon', 'canonical', toUInt64(id), id) = {relay:UInt32})
  UNION ALL
  SELECT relay FROM relay_day WHERE ins <= {as_of:UInt16})
