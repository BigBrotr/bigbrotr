-- The readings whose window overlaps the filter, of the insert days up to a cut. `seconds` is the window, its end
-- excluded: the arrival of a live reading, the `created_at` that another one asked. A reading is written again while it
-- goes on, and its last row alone counts: one that went on after the cut is in the folder of its last day.
WITH
  (SELECT (groupArray(id), groupArray(url)) FROM (
{{urls}}
  )) AS urls,
  if(r.method = 'live',
     (toUInt64(toUnixTimestamp(r.started_at)), toUInt64(intDiv(toUnixTimestamp64Milli(r.ended_at) + 999, 1000))),
     (r.t_from, r.t_to)) AS seconds
SELECT
  r.relay AS k1, toUnixTimestamp64Milli(r.started_at) AS k2, toInt8(r.method) AS k3,
  256 + 4 * length(r.kinds) + 8 * length(r.unread) + 32 * length(mapKeys(r.rejected)) AS weight,
  toUInt16(0) AS src,
  toUInt64(0) AS created_at,
  transform(r.relay, urls.1, urls.2, '') AS url,
  r.relay AS relay_id,
  r.started_at AS started_at,
  r.ended_at AS ended_at,
  toString(r.method) AS method,
  toString(r.access) AS access,
  CAST(r.kinds, 'Array(Tuple(first UInt16, last UInt16))') AS kinds,
  if(r.method = 'live', NULL, r.t_from) AS t_from,
  if(r.method = 'live', NULL, r.t_to) AS t_to,
  if(r.method = 'live', NULL, r.reached) AS reached,
  r.unread AS unread,
  toString(r.outcome) AS outcome,
  nullIf(toString(r.reason), '') AS reason,
  r.received AS received,
  r.compared AS compared,
  CAST(r.rejected, 'Map(String, UInt32)') AS rejected,
  r.unserved AS unserved,
  r.served_by_id AS served_by_id,
  r.bytes AS bytes
FROM readings AS r FINAL
WHERE r.insert_day BETWEEN {first_ins:UInt16} AND {as_of:UInt16}
  -- the window starts in the filter, or the filter in the window: so an empty window counts where it lies
  AND seconds.1 <= {to:UInt64} AND (seconds.1 >= {from:UInt64} OR seconds.2 > {from:UInt64})
  AND ({relay:UInt32} = 0
       OR r.relay IN (SELECT id FROM relays
                      WHERE dictGetOrDefault('canon', 'canonical', toUInt64(id), id) = {relay:UInt32}))
