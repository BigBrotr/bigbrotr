-- The transitions that a filter selects, of the audits that ended up to a cut: the columns of `bb.transition`
-- (docs/spec/data.md#views). The table has no kind, so a filter on kinds reads the events of its ids.
WITH
  (SELECT (groupArray(id), groupArray(url)) FROM (SELECT id, argMax(url, discovered_at) AS url FROM relays GROUP BY id))
    AS urls
SELECT
  t.created_at AS k1, t.id AS k2, t.relay AS k3, toUnixTimestamp64Milli(t.at) AS k4,
  200 AS weight,
  toUInt16(0) AS src,
  lower(hex(t.id)) AS id,
  t.created_at AS created_at,
  transform(dictGetOrDefault('canon', 'canonical', toUInt64(t.relay), t.relay), urls.1, urls.2, '') AS relay,
  toString(t.state) AS change,
  t.at AS observed_at,
  t.session AS session
FROM transitions AS t FINAL
WHERE t.created_at BETWEEN {from:UInt64} AND {to:UInt64}
  AND toUInt16(toDate(t.at, 'UTC')) BETWEEN {first_ins:UInt16} AND {as_of:UInt16}
  AND (empty({kinds:Array(UInt16)})
       OR (t.created_at, t.id) IN (
         SELECT created_at, id FROM events
         WHERE kind IN {kinds:Array(UInt16)} AND created_at BETWEEN {from:UInt64} AND {to:UInt64}
           AND (created_at, id) IN (SELECT created_at, id FROM transitions
                                    WHERE created_at BETWEEN {from:UInt64} AND {to:UInt64})))
  AND ({relay:UInt32} = 0
       OR t.relay IN (SELECT id FROM relays
                      WHERE dictGetOrDefault('canon', 'canonical', toUInt64(id), id) = {relay:UInt32}))
