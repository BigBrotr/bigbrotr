-- The events of one slice {a} to {b} of the month {m} with the ids {i} to {j}, per kind, by what the audits found of
-- their copies on every relay that held them (docs/spec/statistics.md#no-holder-left). No audit marks an event of the
-- kinds {restricted} gone, so they are left out.
INSERT INTO no_holder_left_slice
WITH
  -- the first time of an event on each canonical relay, from any source; a pseudo relay holds nothing
  holders AS (
    SELECT created_at, id, any(s.kind) AS kind, dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r,
           min(first_seen) AS since
    FROM sightings AS s
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
      AND ins <= {d:UInt16}
      AND relay NOT IN (SELECT id FROM relays WHERE network = 'import')
    GROUP BY created_at, id, r),
  audits AS (
    SELECT r, groupArray((t_from, t_to, skipped, last)) AS rows
    FROM (SELECT relay AS r, t_from, t_to, skipped, max(ended) AS last
          FROM ok_windows(a = {a:UInt64}, b = {b:UInt64}, d = {d:UInt16})
          WHERE audit GROUP BY r, t_from, t_to, skipped)
    GROUP BY r),
  gone AS (
    SELECT f.created_at AS created_at, f.id AS id, f.relay AS r,
           multiIf(f.horizon, 'retention', c.cause = '', 'unexplained', c.cause) AS cause
    FROM removals_in_force(a = {a:UInt64}, b = {b:UInt64}, i = {i:String}, j = {j:String}, d = {d:UInt16}) AS f
    LEFT ANY JOIN gone_causes(a = {a:UInt64}, b = {b:UInt64}, i = {i:String}, j = {j:String}, kind_from = 0,
                              kind_to = 65535, author = '', since = toDateTime64(0, 3, 'UTC'),
                              until = toDateTime64(toDate({d:UInt16}) + 1, 3, 'UTC')) AS c
      ON c.created_at = f.created_at AND c.id = f.id AND c.relay = f.relay AND c.at = f.at)
SELECT {m:UInt32}, kind, count(), countIf(unaudited AND NOT caused), countIf(caused),
       countIf(lost AND NOT unaudited), {d:UInt16}
FROM (
  SELECT created_at, id, any(k) AS kind, countIf(cause NOT IN ('', 'unexplained')) > 0 AS caused,
         countIf(NOT audited) > 0 AS unaudited, countIf(cause != 'unexplained') = 0 AS lost
  FROM (
    SELECT h.created_at AS created_at, h.id AS id, h.kind AS k, gone.cause AS cause,
           -- an audit of the event: its window holds it, it asked the kind, and it ended after the first sighting there
           arrayExists(w -> w.1 <= h.created_at AND h.created_at < w.2 AND w.4 > h.since
                            AND NOT arrayExists(s -> s.1 <= h.kind AND h.kind <= s.2, w.3), audits.rows) AS audited
    FROM holders AS h
    LEFT JOIN audits ON audits.r = h.r
    LEFT JOIN gone ON gone.created_at = h.created_at AND gone.id = h.id AND gone.r = h.r
    WHERE NOT has({restricted:Array(UInt16)}, h.kind))
  GROUP BY created_at, id)
GROUP BY kind
