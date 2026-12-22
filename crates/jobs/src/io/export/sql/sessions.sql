-- The closed sessions whose window overlaps the filter and which ended up to a cut (docs/spec/api.md#export): the
-- `created_at` window of a history session, both ends included, and the arrival window of a live one. A session that
-- covers nothing (`t_from = t_to`) says that the relay was asked, so it is a row too.
WITH
  (SELECT (groupArray(id), groupArray(url)) FROM (SELECT id, argMax(url, discovered_at) AS url FROM relays GROUP BY id))
    AS urls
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
  s.remote_ids AS remote_ids,
  s.bytes AS bytes,
  s.messages AS messages,
  s.pages AS pages,
  CAST(s.rejected, 'Map(String, UInt32)') AS rejected,
  arrayMap(x -> lower(hex(x)), s.unserved) AS unserved,
  toString(s.tls) AS tls,
  toString(s.status) AS status,
  s.missing_known AS missing_known
FROM sessions AS s FINAL
WHERE s.status != 'open'
  AND toUInt16(toDate(s.ended, 'UTC')) BETWEEN {first_ins:UInt16} AND {as_of:UInt16}
  AND if(s.method = 'live', toUInt64(toUnixTimestamp(s.started)), s.t_from) <= {to:UInt64}
  AND if(s.method = 'live', toUInt64(toUnixTimestamp(s.ended)), s.t_to) >= {from:UInt64}
  AND ({relay:UInt32} = 0
       OR s.relay IN (SELECT id FROM relays
                      WHERE dictGetOrDefault('canon', 'canonical', toUInt64(id), id) = {relay:UInt32}))
