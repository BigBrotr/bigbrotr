-- The rows of `sightings` that a filter selects up to a cut, one per registry URL (docs/spec/data.md#export).
WITH
  (SELECT (groupArray(id), groupArray(url)) FROM (SELECT id, argMax(url, discovered_at) AS url FROM relays GROUP BY id))
    AS urls
SELECT
  s.created_at AS k1, s.id AS k2, s.relay AS k3, toInt8(s.method) AS k4, s.src AS k5,
  200 AS weight,
  s.src AS src,
  lower(hex(s.id)) AS id,
  s.created_at AS created_at,
  s.kind AS kind,
  transform(s.relay, urls.1, urls.2, '') AS url,
  transform(dictGetOrDefault('canon', 'canonical', toUInt64(s.relay), s.relay), urls.1, urls.2, '') AS relay,
  replaceOne(toString(s.method), '_auth', '') AS method,
  if(endsWith(toString(s.method), '_auth'), 'auth', 'anon') AS access,
  nullIf(s.src, 0) AS import_id,
  s.first_seen AS first_seen,
  toUnixTimestamp64Milli(s.first_seen) AS first_seen_ms,
  toDate(s.ins) AS insert_day
FROM sightings AS s FINAL
WHERE (empty({kinds:Array(UInt16)}) OR s.kind IN {kinds:Array(UInt16)})
  AND s.created_at BETWEEN {from:UInt64} AND {to:UInt64}
  AND s.ins BETWEEN {first_ins:UInt16} AND {as_of:UInt16}
  AND ({relay:UInt32} = 0
       OR s.relay IN (SELECT id FROM relays
                      WHERE dictGetOrDefault('canon', 'canonical', toUInt64(id), id) = {relay:UInt32}))
