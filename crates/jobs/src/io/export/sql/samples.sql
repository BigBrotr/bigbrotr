-- The spot checks that a filter selects up to a cut: the columns of `bb.spot_check` (docs/spec/data.md#views).
WITH
  (SELECT (groupArray(id), groupArray(url)) FROM (SELECT id, argMax(url, discovered_at) AS url FROM relays GROUP BY id))
    AS urls
SELECT
  s.relay AS k1, s.session AS k2, s.id AS k3,
  200 AS weight,
  toUInt16(0) AS src,
  lower(hex(s.id)) AS id,
  s.created_at AS created_at,
  s.kind AS kind,
  transform(dictGetOrDefault('canon', 'canonical', toUInt64(s.relay), s.relay), urls.1, urls.2, '') AS relay,
  s.session AS session,
  toString(s.claim) AS claim,
  toString(s.outcome) AS outcome,
  s.asked_at AS asked_at,
  toDate(s.ins) AS insert_day
FROM samples AS s FINAL
WHERE (empty({kinds:Array(UInt16)}) OR s.kind IN {kinds:Array(UInt16)})
  AND s.created_at BETWEEN {from:UInt64} AND {to:UInt64}
  AND s.ins BETWEEN {first_ins:UInt16} AND {as_of:UInt16}
  AND ({relay:UInt32} = 0
       OR s.relay IN (SELECT id FROM relays
                      WHERE dictGetOrDefault('canon', 'canonical', toUInt64(id), id) = {relay:UInt32}))
