-- The rows of delay_first of the insert day {d} (docs/spec/statistics.md#delay-first), from delay_first_part. A late
-- arrival is of a burst with 20 of one relay in one minute; else it is backdated when a history session of another relay
-- covered its second for its kind and ended before {d}, but not for the kinds {restricted}, whose absence no session
-- proves. The sessions are not compared with the arrivals one by one: a running sum over the ends of their windows
-- counts, per set of skipped kinds, those that hold a second, of every relay and of the relay of the arrival.
INSERT INTO delay_first_next
WITH
  toDateTime64(toDate({d:UInt16}), 3, 'UTC') AS day_from,
  burst AS (
    SELECT relay, minute FROM delay_first_part WHERE ins = {d:UInt16} AND minute != 0
    GROUP BY relay, minute HAVING sum(n) >= 20),
  alone AS (
    SELECT DISTINCT second, kind, relay FROM delay_first_part
    WHERE ins = {d:UInt16} AND minute != 0 AND (relay, minute) NOT IN burst
      AND NOT has({restricted:Array(UInt16)}, kind)),
  walks AS (
    SELECT dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r, t_from, t_to,
           JSONExtract(filter, 'kept', 'Array(Tuple(UInt16, UInt16))') AS kept,
           -- with a list of kept kinds, the skipped ones are the kinds between its runs
           if(JSONHas(filter, 'kept'),
              arrayFilter(k -> k.1 <= k.2, arrayZip(arrayPushFront(arrayMap(k -> k.2 + 1, kept), 0),
                                                    arrayPushBack(arrayMap(k -> k.1 - 1, kept), 65535))),
              JSONExtract(filter, 'skipped', 'Array(Tuple(UInt16, UInt16))')) AS skipped,
           arrayDistinct(arrayFilter(x -> t_from <= x AND x < t_to,
                                     JSONExtract(filter, 'saturated',
                                                 'Array(Tuple(second UInt64, kinds Array(UInt16)))').second)) AS full
    FROM sessions FINAL
    WHERE method IN ('req', 'neg') AND status != 'open' AND ended < day_from AND t_from < t_to),
  covered AS (
    SELECT DISTINCT second, kind, r AS relay
    FROM (
      SELECT second, kind, r, arrival,
             sum(step) OVER (PARTITION BY skipped ORDER BY second, arrival) AS every,
             sum(step) OVER (PARTITION BY skipped, r ORDER BY second, arrival) AS own
      FROM (
        -- a window begins and ends, and a saturated second is a gap in it
        SELECT r, skipped, end.1 AS second, end.2 AS step, 0 AS arrival, 0 AS kind
        FROM walks
        ARRAY JOIN arrayConcat([(t_from, 1), (t_to, -1)], arrayMap(x -> (x, -1), full),
                               arrayMap(x -> (x + 1, 1), full)) AS end
        UNION ALL
        SELECT relay, skipped, second, 0, 1, kind
        FROM alone CROSS JOIN (SELECT DISTINCT skipped FROM walks) AS notes
        WHERE NOT arrayExists(k -> kind BETWEEN k.1 AND k.2, skipped)))
    WHERE arrival = 1 AND every > own)
SELECT month, kind, b, late, {d:UInt16}, sum(n)
FROM (
  SELECT month, kind, b, n,
         multiIf(minute = 0, 'no', (relay, minute) IN burst, 'sync', (second, kind, relay) IN covered, 'backdated',
                 'unclassified') AS late
  FROM delay_first_part
  WHERE ins = {d:UInt16})
GROUP BY month, kind, b, late
