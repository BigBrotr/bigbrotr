-- The horizons whose window overlaps the filter, of the insert days up to a cut: the columns of `bb.retention`
-- (docs/spec/data.md#views), but for `kind`, which the view of a folder reads from `kinds_skipped`. The filter on kinds
-- takes no row out, as with the sessions.
WITH
  (SELECT (groupArray(id), groupArray(url)) FROM (
{{urls}}
  )) AS urls
SELECT
  h.relay AS k1, toUnixTimestamp64Milli(h.at) AS k2, h.session AS k3,
  200 AS weight,
  toUInt16(0) AS src,
  toUInt64(0) AS created_at,
  transform(dictGetOrDefault('canon', 'canonical', toUInt64(h.relay), h.relay), urls.1, urls.2, '') AS relay,
  toString(h.access) AS access,
  h.at AS observed_at,
  h.ended AS ended,
  h.session AS session,
  h.t_from AS t_from,
  h.t_min AS t_min,
  h.n AS gone_events,
  CAST(h.skipped, 'Array(Tuple(first UInt16, last UInt16))') AS kinds_skipped
FROM retention AS h
WHERE h.ins BETWEEN {first_ins:UInt16} AND {as_of:UInt16}
  AND h.t_from <= {to:UInt64} AND h.t_min > {from:UInt64}
  AND ({relay:UInt32} = 0
       OR h.relay IN (SELECT id FROM relays
                      WHERE dictGetOrDefault('canon', 'canonical', toUInt64(id), id) = {relay:UInt32}))
