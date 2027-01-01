-- The rows of `copy_changes` that a filter selects up to a cut, one per key: a change that was noticed in two ways
-- has two.
WITH
  (SELECT (groupArray(id), groupArray(url)) FROM (
{{urls}}
  )) AS urls
SELECT
  p.created_at AS k1, p.id AS k2, p.relay_url_id AS k3, p.change_number AS k4, toInt8(p.method) AS k5, toInt8(p.with_login) AS k6,
  p.import_id AS k7,
  200 AS weight,
  p.import_id AS src,
  lower(hex(p.id)) AS id,
  p.created_at AS created_at,
  p.kind AS kind,
  transform(p.relay_url_id, urls.1, urls.2, '') AS url,
  transform(dictGetOrDefault('relay_of_url_now', 'relay_id', toUInt64(p.relay_url_id), p.relay_url_id), urls.1, urls.2, '') AS relay,
  p.change_number AS change_number,
  toString(p.method) AS method,
  p.with_login AS with_login,
  nullIf(p.import_id, 0) AS import_id,
  p.noticed_at AS noticed_at,
  toUnixTimestamp64Milli(p.noticed_at) AS noticed_ms,
  toDate(p.insert_day) AS insert_day
FROM copy_changes AS p FINAL
WHERE (empty({kinds:Array(UInt16)}) OR p.kind IN {kinds:Array(UInt16)})
  AND p.created_at BETWEEN {from:UInt64} AND {to:UInt64}
  AND p.insert_day BETWEEN {first_insert_day:UInt16} AND {as_of:UInt16}
  AND ({relay:UInt32} = 0
       OR p.relay_url_id IN (SELECT id FROM relay_urls
                      WHERE dictGetOrDefault('relay_of_url_now', 'relay_id', toUInt64(id), id) = {relay:UInt32}))
