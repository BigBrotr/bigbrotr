-- The rows of `presence_changes` that a filter selects up to a cut, one per key: a change that was noticed in two ways
-- has two.
WITH
  (SELECT (groupArray(id), groupArray(url)) FROM (
{{urls}}
  )) AS urls
SELECT
  p.created_at AS k1, p.id AS k2, p.relay AS k3, p.seq AS k4, toInt8(p.method) AS k5, toInt8(p.access) AS k6,
  p.import_id AS k7,
  200 AS weight,
  p.import_id AS src,
  lower(hex(p.id)) AS id,
  p.created_at AS created_at,
  p.kind AS kind,
  transform(p.relay, urls.1, urls.2, '') AS url,
  transform(dictGetOrDefault('canon', 'canonical', toUInt64(p.relay), p.relay), urls.1, urls.2, '') AS relay,
  p.seq AS seq,
  toString(p.method) AS method,
  toString(p.access) AS access,
  nullIf(p.import_id, 0) AS import_id,
  p.noticed_at AS noticed_at,
  toUnixTimestamp64Milli(p.noticed_at) AS noticed_ms,
  toDate(p.insert_day) AS insert_day
FROM presence_changes AS p FINAL
WHERE (empty({kinds:Array(UInt16)}) OR p.kind IN {kinds:Array(UInt16)})
  AND p.created_at BETWEEN {from:UInt64} AND {to:UInt64}
  AND p.insert_day BETWEEN {first_ins:UInt16} AND {as_of:UInt16}
  AND ({relay:UInt32} = 0
       OR p.relay IN (SELECT id FROM relays
                      WHERE dictGetOrDefault('canon', 'canonical', toUInt64(id), id) = {relay:UInt32}))
