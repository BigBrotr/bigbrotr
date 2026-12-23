-- The closed sessions whose window overlaps the filter and which ended up to a cut (docs/spec/data.md#export).
-- `seconds` is the window, its end excluded: the arrival of a live session, the `created_at` window of another one.
WITH
  (SELECT (groupArray(id), groupArray(url)) FROM (SELECT id, argMax(url, discovered_at) AS url FROM relays GROUP BY id))
    AS urls,
  if(s.method = 'live',
     (toUInt64(toUnixTimestamp(s.started)), toUInt64(intDiv(toUnixTimestamp64Milli(s.ended) + 999, 1000))),
     {{asked}}) AS seconds
SELECT
  s.relay AS k1, toInt8(s.method) AS k2, s.id AS k3,
  256 + length(s.filter) + 72 * length(s.unserved) + 32 * length(mapKeys(s.rejected)) AS weight,
  toUInt16(0) AS src,
  toUInt64(0) AS created_at,
  s.id AS id,
  transform(s.relay, urls.1, urls.2, '') AS url,
  s.relay AS relay_id,
  toString(s.access) AS access,
  toString(s.method) AS method,
  s.filter AS filter,
  s.t_from AS t_from,
  s.t_to AS t_to,
  s.started AS started,
  s.ended AS ended,
  s.found AS found,
  s.missing AS missing,
  if(s.method = 'neg', s.remote_ids, NULL) AS remote_ids,
  s.bytes AS bytes,
  s.messages AS messages,
  s.pages AS pages,
  CAST(s.rejected, 'Map(String, UInt32)') AS rejected,
  arrayMap(x -> lower(hex(x)), s.unserved) AS unserved,
  toString(s.tls) AS tls,
  toString(s.status) AS status,
  nullIf(s.compared, 0) AS compared,
  s.missing_known AS missing_known
FROM sessions AS s FINAL
WHERE s.status != 'open'
  AND toUInt16(toDate(s.ended, 'UTC')) BETWEEN {first_ins:UInt16} AND {as_of:UInt16}
  -- the window starts in the filter, or the filter in the window: so an empty window counts where it lies
  AND seconds.1 <= {to:UInt64} AND (seconds.1 >= {from:UInt64} OR seconds.2 > {from:UInt64})
  AND ({relay:UInt32} = 0
       OR s.relay IN (SELECT id FROM relays
                      WHERE dictGetOrDefault('canon', 'canonical', toUInt64(id), id) = {relay:UInt32}))
