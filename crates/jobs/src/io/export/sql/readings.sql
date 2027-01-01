-- The readings whose window overlaps the filter, of the insert days up to a cut. `seconds` is the window, its end
-- excluded: the arrival of a live reading, the `created_at` that another one asked. A reading is written again while it
-- goes on, and its last row alone counts: one that went on after the cut is in the folder of its last day.
WITH
  (SELECT (groupArray(id), groupArray(url)) FROM (
{{urls}}
  )) AS urls,
  if(r.looks_at = 'live',
     (toUInt64(toUnixTimestamp(r.started_at)), toUInt64(intDiv(toUnixTimestamp64Milli(r.ended_at) + 999, 1000))),
     (r.created_from, r.created_to)) AS seconds
SELECT
  r.relay_url_id AS k1, toUnixTimestamp64Milli(r.started_at) AS k2, toInt8(r.looks_at) AS k3,
  256 + 4 * length(r.kinds) + 8 * length(r.incomplete_created_at) + 32 * length(mapKeys(r.events_rejected)) AS weight,
  toUInt16(0) AS src,
  toUInt64(0) AS created_at,
  transform(r.relay_url_id, urls.1, urls.2, '') AS url,
  r.relay_url_id AS relay_url_id,
  r.started_at AS started_at,
  r.ended_at AS ended_at,
  toString(r.looks_at) AS looks_at,
  r.with_login AS with_login,
  CAST(r.kinds, 'Array(Tuple(first UInt16, last UInt16))') AS kinds,
  if(r.looks_at = 'live', NULL, r.created_from) AS created_from,
  if(r.looks_at = 'live', NULL, r.created_to) AS created_to,
  if(r.looks_at = 'live', NULL, r.read_back_to) AS read_back_to,
  r.incomplete_created_at AS incomplete_created_at,
  r.listed AS listed,
  toString(r.outcome) AS outcome,
  nullIf(toString(r.reason), '') AS reason,
  r.events_received AS events_received,
  r.copies_compared AS copies_compared,
  CAST(r.events_rejected, 'Map(String, UInt32)') AS events_rejected,
  r.ids_not_given AS ids_not_given,
  r.events_given_by_id AS events_given_by_id,
  r.copies_unanswered AS copies_unanswered,
  r.bytes_received AS bytes_received
FROM readings AS r FINAL
WHERE r.insert_day BETWEEN {first_insert_day:UInt16} AND {as_of:UInt16}
  -- the window starts in the filter, or the filter in the window: so an empty window counts where it lies
  AND seconds.1 <= {to:UInt64} AND (seconds.1 >= {from:UInt64} OR seconds.2 > {from:UInt64})
  AND ({relay:UInt32} = 0
       OR r.relay_url_id IN (SELECT id FROM relay_urls
                      WHERE dictGetOrDefault('relay_of_url_now', 'relay_id', toUInt64(id), id) = {relay:UInt32}))
