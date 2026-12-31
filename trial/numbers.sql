-- #3102, the model part: the old count of the arrival spread and the new one, on one real record. For the lead, on staging.
-- Made by /work/scratch/3102/numbers_file.py from the texts of the product: crates/jobs/sql/arrival_spread.sql of dev, and the insert
-- and the view live_arrival of the branch 3102-count. Put in by hand: the parameters, the relay map as a value (the dictionary of the
-- jobs is not asked, so both sides use one map), and the text of removed_whole, a view that staging has not.
-- READ ONLY: seven SELECTs, readonly = 1 in each, nothing is written or made. The tables: sightings, relay_canon, relays, prune_log,
-- prune_keys of the database bigbrotr; the last one reads system.query_log.
-- HOW: readonly = 1 stands inside each statement, so the client runs it only without its flag --readonly 2.
-- LIMITS in each: 2 threads, and the memory, the seconds and the rows that stand at its end. Past one of them the engine ends it with
-- an error and gives nothing. Code 158 (too many rows) comes before it reads: then leave it out, a smaller one says the same.
-- WHY NOT THE TABLE of staging: an event counts 8 days after it came first, and the record there begins on 28 December, so the old
-- table has no row before 5 January. The two statements are asked for the events that are there now. Both see one state of the record.
-- TRIED on my own engine with 9.5 million live arrivals of 29 and 30 December: 0 rows differ of 2,844, 1,375,393 events on both
-- sides, 4.4 s, 246 MB. With the 7 days of the new count made 1 minute: 518 rows differ, so a wrong count is seen.
-- ORDER: 1 first; when it is right 2 and 3; then 4 to 7.

-- 1. One hour of created_at, 29 December 12:00 to 13:00 UTC: does it run, and how much does it read?
-- MUST SHOW: rows_that_differ = 0, events_old = events_new, and both more than 0.
SELECT countIf(old != new) AS rows_that_differ, count() AS rows, sum(old) AS events_old, sum(new) AS events_new
FROM (
SELECT month, kind, kb, b, ins, sum(old) AS old, sum(new) AS new FROM (
SELECT month, kind, kb, b, toUInt16(ins) AS ins, n AS old, 0 AS new FROM (
SELECT toYYYYMM(toDateTime(least(created_at, 4294967295))) AS month, kind,
       multiIf(k >= 50, 50, k >= 20, 20, k >= 10, 10, k >= 5, 5, k >= 3, 3, 2) AS kb,
       if(s = 0, 0, toInt8(floor(log2(s))) + 1) AS b, f + 8 AS ins, count() AS n
FROM (
  SELECT created_at, any(kind) AS kind,
         mapValues(minMap(map(transform(relay, (SELECT (groupArray(relay), groupArray(canonical)) FROM (SELECT relay, argMax(canonical, version) AS canonical FROM bigbrotr.relay_canon GROUP BY relay)).1, (SELECT (groupArray(relay), groupArray(canonical)) FROM (SELECT relay, argMax(canonical, version) AS canonical FROM bigbrotr.relay_canon GROUP BY relay)).2, relay),
                              toUnixTimestamp64Milli(first_seen)))) AS ts,
         arrayMin(ts) AS t0, toUInt16(intDiv(t0, 86400000)) AS f,
         arrayFilter(t -> t <= t0 + 604800000, ts) AS w, length(w) AS k, arrayMax(w) - t0 AS s
  FROM bigbrotr.sightings
  WHERE created_at BETWEEN 1798545600 AND 1798549199 AND id BETWEEN unhex('0000000000000000000000000000000000000000000000000000000000000000') AND unhex('ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff')
    AND ins <= toUInt16(20825) AND method IN ('live', 'live_auth') AND src = 0
    AND relay NOT IN (SELECT id FROM bigbrotr.relays WHERE network = 'import')
    AND (true OR (created_at, id) IN (
      SELECT created_at, id FROM bigbrotr.sightings
      WHERE created_at BETWEEN 1798545600 AND 1798549199 AND id BETWEEN unhex('0000000000000000000000000000000000000000000000000000000000000000') AND unhex('ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff')
        AND ins BETWEEN toInt32(toUInt16(20808)) - 8 AND toInt32(toUInt16(20825)) - 7
        AND intDiv(toUnixTimestamp(first_seen), 86400) BETWEEN toInt32(toUInt16(20808)) - 8 AND toInt32(toUInt16(20825)) - 8
        AND method IN ('live', 'live_auth') AND src = 0))
    AND NOT has((SELECT months FROM (SELECT groupUniqArrayArrayIf(JSONExtract(arg, 'Array(UInt32)'), what IN ('months', 'provenance', 'keep')) AS months,
       groupArrayArrayIf(arrayMap(kind -> (kind, toDate(at, 'UTC'), toUInt32(JSONExtractUInt(arg, 'before'))),
                                  JSONExtract(arg, 'kinds', 'Array(UInt16)')), what = 'kind') AS kinds
FROM bigbrotr.prune_log FINAL)),
                multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1,
                        toYYYYMM(toDateTime(least(created_at, 4294967295)))))
  GROUP BY created_at, id
  HAVING f + 8 BETWEEN toUInt16(20808) AND toUInt16(20825) AND k >= 2
)
GROUP BY month, kind, kb, b, ins)
UNION ALL
SELECT toYYYYMM(month) AS month, kind, relays_from AS kb, toInt8(bitCount(under_ms - 1)) AS b, toUInt16(day) + 8 AS ins, 0 AS old, events AS new FROM (
SELECT 1, toDate(intDiv(first, 86400000)) AS day, month, kind,
       roundDown(length(within), [2, 3, 5, 10, 20, 50]) AS relays_from,
       greatest(1, 2 * roundToExp2(arrayMax(within) - first)) AS under_ms, count() AS events
FROM (
  SELECT any(month) AS month, any(kind) AS kind, mapValues(minMap(map(canonical, at_ms))) AS arrivals,
         arrayMin(arrivals) AS first, arrayFilter(at -> at <= first + 604800000, arrivals) AS within
  FROM (
WITH
  (SELECT (groupArray(relay), groupArray(canonical)) FROM (
     SELECT relay, argMax(canonical, version) AS canonical FROM bigbrotr.relay_canon
     WHERE version <= 4294967295 GROUP BY relay)) AS map,
  (SELECT (months, kinds) FROM (SELECT groupUniqArrayArrayIf(JSONExtract(arg, 'Array(UInt32)'), what IN ('months', 'provenance', 'keep')) AS months,
       groupArrayArrayIf(arrayMap(kind -> (kind, toDate(at, 'UTC'), toUInt32(JSONExtractUInt(arg, 'before'))),
                                  JSONExtract(arg, 'kinds', 'Array(UInt16)')), what = 'kind') AS kinds
FROM bigbrotr.prune_log FINAL)) AS gone
SELECT created_at, id, kind, toStartOfMonth(toDateTime(least(created_at, 4294967295), 'UTC')) AS month,
       transform(relay, map.1, map.2, relay) AS canonical, toUnixTimestamp64Milli(first_seen) AS at_ms
FROM bigbrotr.sightings
WHERE created_at BETWEEN 1798545600 AND 1798549199 AND id BETWEEN unhex('0000000000000000000000000000000000000000000000000000000000000000') AND unhex('ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff')
  AND method IN ('live', 'live_auth') AND src = 0
  AND relay NOT IN (SELECT id FROM bigbrotr.relays WHERE network = 'import')
  AND NOT has(gone.1, multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1, toYYYYMM(month)))
  AND NOT arrayExists(k -> k.1 = kind AND created_at < toUnixTimestamp(toDateTime(k.2 + 1, 'UTC'))
                           AND (k.3 = 0 OR toYYYYMM(month) < k.3), gone.2)
  AND (created_at, id) NOT IN (
    SELECT created_at, id FROM bigbrotr.prune_keys
    WHERE created_at BETWEEN 1798545600 AND 1798549199 AND id BETWEEN unhex('0000000000000000000000000000000000000000000000000000000000000000') AND unhex('ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff'))
  -- an arrival is written on its day or just after midnight
  AND (toDate(0) = toDate(0) OR (created_at, id) IN (
    SELECT created_at, id FROM bigbrotr.sightings
    WHERE created_at BETWEEN 1798545600 AND 1798549199
      AND id BETWEEN unhex('0000000000000000000000000000000000000000000000000000000000000000') AND unhex('ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff')
      AND method IN ('live', 'live_auth') AND src = 0
      AND ins BETWEEN toUInt16(toDate(0)) AND toUInt16(toDate(20817)) + 1
      AND toDate(first_seen, 'UTC') BETWEEN toDate(0) AND toDate(20817))))
  GROUP BY created_at, id
  HAVING length(within) >= 2)
WHERE day BETWEEN toDate(20800) AND toDate(20817)
GROUP BY ALL))
GROUP BY month, kind, kb, b, ins)
SETTINGS max_threads = 2, max_memory_usage = 1000000000, max_execution_time = 60, max_rows_to_read = 100000000, readonly = 1,
         enable_shared_storage_snapshot_in_query = 1, optimize_aggregation_in_order = 1, log_comment = '3102-hour';

-- 2. created_at of 29 and 30 December, every arrival up to the end of 30 December: the way of a count of all.
-- MUST SHOW: rows_that_differ = 0, events_old = events_new.
SELECT countIf(old != new) AS rows_that_differ, count() AS rows, sum(old) AS events_old, sum(new) AS events_new
FROM (
SELECT month, kind, kb, b, ins, sum(old) AS old, sum(new) AS new FROM (
SELECT month, kind, kb, b, toUInt16(ins) AS ins, n AS old, 0 AS new FROM (
SELECT toYYYYMM(toDateTime(least(created_at, 4294967295))) AS month, kind,
       multiIf(k >= 50, 50, k >= 20, 20, k >= 10, 10, k >= 5, 5, k >= 3, 3, 2) AS kb,
       if(s = 0, 0, toInt8(floor(log2(s))) + 1) AS b, f + 8 AS ins, count() AS n
FROM (
  SELECT created_at, any(kind) AS kind,
         mapValues(minMap(map(transform(relay, (SELECT (groupArray(relay), groupArray(canonical)) FROM (SELECT relay, argMax(canonical, version) AS canonical FROM bigbrotr.relay_canon GROUP BY relay)).1, (SELECT (groupArray(relay), groupArray(canonical)) FROM (SELECT relay, argMax(canonical, version) AS canonical FROM bigbrotr.relay_canon GROUP BY relay)).2, relay),
                              toUnixTimestamp64Milli(first_seen)))) AS ts,
         arrayMin(ts) AS t0, toUInt16(intDiv(t0, 86400000)) AS f,
         arrayFilter(t -> t <= t0 + 604800000, ts) AS w, length(w) AS k, arrayMax(w) - t0 AS s
  FROM bigbrotr.sightings
  WHERE created_at BETWEEN 1798502400 AND 1798675199 AND id BETWEEN unhex('0000000000000000000000000000000000000000000000000000000000000000') AND unhex('ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff')
    AND ins <= toUInt16(20825) AND method IN ('live', 'live_auth') AND src = 0
    AND relay NOT IN (SELECT id FROM bigbrotr.relays WHERE network = 'import')
    AND (true OR (created_at, id) IN (
      SELECT created_at, id FROM bigbrotr.sightings
      WHERE created_at BETWEEN 1798502400 AND 1798675199 AND id BETWEEN unhex('0000000000000000000000000000000000000000000000000000000000000000') AND unhex('ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff')
        AND ins BETWEEN toInt32(toUInt16(20808)) - 8 AND toInt32(toUInt16(20825)) - 7
        AND intDiv(toUnixTimestamp(first_seen), 86400) BETWEEN toInt32(toUInt16(20808)) - 8 AND toInt32(toUInt16(20825)) - 8
        AND method IN ('live', 'live_auth') AND src = 0))
    AND NOT has((SELECT months FROM (SELECT groupUniqArrayArrayIf(JSONExtract(arg, 'Array(UInt32)'), what IN ('months', 'provenance', 'keep')) AS months,
       groupArrayArrayIf(arrayMap(kind -> (kind, toDate(at, 'UTC'), toUInt32(JSONExtractUInt(arg, 'before'))),
                                  JSONExtract(arg, 'kinds', 'Array(UInt16)')), what = 'kind') AS kinds
FROM bigbrotr.prune_log FINAL)),
                multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1,
                        toYYYYMM(toDateTime(least(created_at, 4294967295)))))
  GROUP BY created_at, id
  HAVING f + 8 BETWEEN toUInt16(20808) AND toUInt16(20825) AND k >= 2
)
GROUP BY month, kind, kb, b, ins)
UNION ALL
SELECT toYYYYMM(month) AS month, kind, relays_from AS kb, toInt8(bitCount(under_ms - 1)) AS b, toUInt16(day) + 8 AS ins, 0 AS old, events AS new FROM (
SELECT 1, toDate(intDiv(first, 86400000)) AS day, month, kind,
       roundDown(length(within), [2, 3, 5, 10, 20, 50]) AS relays_from,
       greatest(1, 2 * roundToExp2(arrayMax(within) - first)) AS under_ms, count() AS events
FROM (
  SELECT any(month) AS month, any(kind) AS kind, mapValues(minMap(map(canonical, at_ms))) AS arrivals,
         arrayMin(arrivals) AS first, arrayFilter(at -> at <= first + 604800000, arrivals) AS within
  FROM (
WITH
  (SELECT (groupArray(relay), groupArray(canonical)) FROM (
     SELECT relay, argMax(canonical, version) AS canonical FROM bigbrotr.relay_canon
     WHERE version <= 4294967295 GROUP BY relay)) AS map,
  (SELECT (months, kinds) FROM (SELECT groupUniqArrayArrayIf(JSONExtract(arg, 'Array(UInt32)'), what IN ('months', 'provenance', 'keep')) AS months,
       groupArrayArrayIf(arrayMap(kind -> (kind, toDate(at, 'UTC'), toUInt32(JSONExtractUInt(arg, 'before'))),
                                  JSONExtract(arg, 'kinds', 'Array(UInt16)')), what = 'kind') AS kinds
FROM bigbrotr.prune_log FINAL)) AS gone
SELECT created_at, id, kind, toStartOfMonth(toDateTime(least(created_at, 4294967295), 'UTC')) AS month,
       transform(relay, map.1, map.2, relay) AS canonical, toUnixTimestamp64Milli(first_seen) AS at_ms
FROM bigbrotr.sightings
WHERE created_at BETWEEN 1798502400 AND 1798675199 AND id BETWEEN unhex('0000000000000000000000000000000000000000000000000000000000000000') AND unhex('ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff')
  AND method IN ('live', 'live_auth') AND src = 0
  AND relay NOT IN (SELECT id FROM bigbrotr.relays WHERE network = 'import')
  AND NOT has(gone.1, multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1, toYYYYMM(month)))
  AND NOT arrayExists(k -> k.1 = kind AND created_at < toUnixTimestamp(toDateTime(k.2 + 1, 'UTC'))
                           AND (k.3 = 0 OR toYYYYMM(month) < k.3), gone.2)
  AND (created_at, id) NOT IN (
    SELECT created_at, id FROM bigbrotr.prune_keys
    WHERE created_at BETWEEN 1798502400 AND 1798675199 AND id BETWEEN unhex('0000000000000000000000000000000000000000000000000000000000000000') AND unhex('ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff'))
  -- an arrival is written on its day or just after midnight
  AND (toDate(0) = toDate(0) OR (created_at, id) IN (
    SELECT created_at, id FROM bigbrotr.sightings
    WHERE created_at BETWEEN 1798502400 AND 1798675199
      AND id BETWEEN unhex('0000000000000000000000000000000000000000000000000000000000000000') AND unhex('ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff')
      AND method IN ('live', 'live_auth') AND src = 0
      AND ins BETWEEN toUInt16(toDate(0)) AND toUInt16(toDate(20817)) + 1
      AND toDate(first_seen, 'UTC') BETWEEN toDate(0) AND toDate(20817))))
  GROUP BY created_at, id
  HAVING length(within) >= 2)
WHERE day BETWEEN toDate(20800) AND toDate(20817)
GROUP BY ALL))
GROUP BY month, kind, kb, b, ins)
SETTINGS max_threads = 2, max_memory_usage = 3000000000, max_execution_time = 300, max_rows_to_read = 600000000, readonly = 1,
         enable_shared_storage_snapshot_in_query = 1, optimize_aggregation_in_order = 1, log_comment = '3102-days';

-- 3. created_at of December and January, first arrival on 30 December: the way of the job of one day.
-- MUST SHOW: rows_that_differ = 0, events_old = events_new.
SELECT countIf(old != new) AS rows_that_differ, count() AS rows, sum(old) AS events_old, sum(new) AS events_new
FROM (
SELECT month, kind, kb, b, ins, sum(old) AS old, sum(new) AS new FROM (
SELECT month, kind, kb, b, toUInt16(ins) AS ins, n AS old, 0 AS new FROM (
SELECT toYYYYMM(toDateTime(least(created_at, 4294967295))) AS month, kind,
       multiIf(k >= 50, 50, k >= 20, 20, k >= 10, 10, k >= 5, 5, k >= 3, 3, 2) AS kb,
       if(s = 0, 0, toInt8(floor(log2(s))) + 1) AS b, f + 8 AS ins, count() AS n
FROM (
  SELECT created_at, any(kind) AS kind,
         mapValues(minMap(map(transform(relay, (SELECT (groupArray(relay), groupArray(canonical)) FROM (SELECT relay, argMax(canonical, version) AS canonical FROM bigbrotr.relay_canon GROUP BY relay)).1, (SELECT (groupArray(relay), groupArray(canonical)) FROM (SELECT relay, argMax(canonical, version) AS canonical FROM bigbrotr.relay_canon GROUP BY relay)).2, relay),
                              toUnixTimestamp64Milli(first_seen)))) AS ts,
         arrayMin(ts) AS t0, toUInt16(intDiv(t0, 86400000)) AS f,
         arrayFilter(t -> t <= t0 + 604800000, ts) AS w, length(w) AS k, arrayMax(w) - t0 AS s
  FROM bigbrotr.sightings
  WHERE created_at BETWEEN 1796083200 AND 1801439999 AND id BETWEEN unhex('0000000000000000000000000000000000000000000000000000000000000000') AND unhex('ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff')
    AND ins <= toUInt16(20825) AND method IN ('live', 'live_auth') AND src = 0
    AND relay NOT IN (SELECT id FROM bigbrotr.relays WHERE network = 'import')
    AND (false OR (created_at, id) IN (
      SELECT created_at, id FROM bigbrotr.sightings
      WHERE created_at BETWEEN 1796083200 AND 1801439999 AND id BETWEEN unhex('0000000000000000000000000000000000000000000000000000000000000000') AND unhex('ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff')
        AND ins BETWEEN toInt32(toUInt16(20825)) - 8 AND toInt32(toUInt16(20825)) - 7
        AND intDiv(toUnixTimestamp(first_seen), 86400) BETWEEN toInt32(toUInt16(20825)) - 8 AND toInt32(toUInt16(20825)) - 8
        AND method IN ('live', 'live_auth') AND src = 0))
    AND NOT has((SELECT months FROM (SELECT groupUniqArrayArrayIf(JSONExtract(arg, 'Array(UInt32)'), what IN ('months', 'provenance', 'keep')) AS months,
       groupArrayArrayIf(arrayMap(kind -> (kind, toDate(at, 'UTC'), toUInt32(JSONExtractUInt(arg, 'before'))),
                                  JSONExtract(arg, 'kinds', 'Array(UInt16)')), what = 'kind') AS kinds
FROM bigbrotr.prune_log FINAL)),
                multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1,
                        toYYYYMM(toDateTime(least(created_at, 4294967295)))))
  GROUP BY created_at, id
  HAVING f + 8 BETWEEN toUInt16(20825) AND toUInt16(20825) AND k >= 2
)
GROUP BY month, kind, kb, b, ins)
UNION ALL
SELECT toYYYYMM(month) AS month, kind, relays_from AS kb, toInt8(bitCount(under_ms - 1)) AS b, toUInt16(day) + 8 AS ins, 0 AS old, events AS new FROM (
SELECT 1, toDate(intDiv(first, 86400000)) AS day, month, kind,
       roundDown(length(within), [2, 3, 5, 10, 20, 50]) AS relays_from,
       greatest(1, 2 * roundToExp2(arrayMax(within) - first)) AS under_ms, count() AS events
FROM (
  SELECT any(month) AS month, any(kind) AS kind, mapValues(minMap(map(canonical, at_ms))) AS arrivals,
         arrayMin(arrivals) AS first, arrayFilter(at -> at <= first + 604800000, arrivals) AS within
  FROM (
WITH
  (SELECT (groupArray(relay), groupArray(canonical)) FROM (
     SELECT relay, argMax(canonical, version) AS canonical FROM bigbrotr.relay_canon
     WHERE version <= 4294967295 GROUP BY relay)) AS map,
  (SELECT (months, kinds) FROM (SELECT groupUniqArrayArrayIf(JSONExtract(arg, 'Array(UInt32)'), what IN ('months', 'provenance', 'keep')) AS months,
       groupArrayArrayIf(arrayMap(kind -> (kind, toDate(at, 'UTC'), toUInt32(JSONExtractUInt(arg, 'before'))),
                                  JSONExtract(arg, 'kinds', 'Array(UInt16)')), what = 'kind') AS kinds
FROM bigbrotr.prune_log FINAL)) AS gone
SELECT created_at, id, kind, toStartOfMonth(toDateTime(least(created_at, 4294967295), 'UTC')) AS month,
       transform(relay, map.1, map.2, relay) AS canonical, toUnixTimestamp64Milli(first_seen) AS at_ms
FROM bigbrotr.sightings
WHERE created_at BETWEEN 1796083200 AND 1801439999 AND id BETWEEN unhex('0000000000000000000000000000000000000000000000000000000000000000') AND unhex('ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff')
  AND method IN ('live', 'live_auth') AND src = 0
  AND relay NOT IN (SELECT id FROM bigbrotr.relays WHERE network = 'import')
  AND NOT has(gone.1, multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1, toYYYYMM(month)))
  AND NOT arrayExists(k -> k.1 = kind AND created_at < toUnixTimestamp(toDateTime(k.2 + 1, 'UTC'))
                           AND (k.3 = 0 OR toYYYYMM(month) < k.3), gone.2)
  AND (created_at, id) NOT IN (
    SELECT created_at, id FROM bigbrotr.prune_keys
    WHERE created_at BETWEEN 1796083200 AND 1801439999 AND id BETWEEN unhex('0000000000000000000000000000000000000000000000000000000000000000') AND unhex('ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff'))
  -- an arrival is written on its day or just after midnight
  AND (toDate(20817) = toDate(0) OR (created_at, id) IN (
    SELECT created_at, id FROM bigbrotr.sightings
    WHERE created_at BETWEEN 1796083200 AND 1801439999
      AND id BETWEEN unhex('0000000000000000000000000000000000000000000000000000000000000000') AND unhex('ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff')
      AND method IN ('live', 'live_auth') AND src = 0
      AND ins BETWEEN toUInt16(toDate(20817)) AND toUInt16(toDate(20817)) + 1
      AND toDate(first_seen, 'UTC') BETWEEN toDate(20817) AND toDate(20817))))
  GROUP BY created_at, id
  HAVING length(within) >= 2)
WHERE day BETWEEN toDate(20817) AND toDate(20817)
GROUP BY ALL))
GROUP BY month, kind, kb, b, ins)
SETTINGS max_threads = 2, max_memory_usage = 4000000000, max_execution_time = 300, max_rows_to_read = 1500000000, readonly = 1,
         enable_shared_storage_snapshot_in_query = 1, optimize_aggregation_in_order = 1, log_comment = '3102-day';

-- 4. The numbers of 2 as a reader gets them, the 24 largest rows.
-- MUST SHOW: in each row the three numbers of old are those of new.
SELECT month, kind, kb AS relays_from, sum(old) AS events_old, sum(new) AS events_new,
       toUInt32(exp2(quantileExactWeighted(0.5)(b, old))) AS half_under_ms_old, toUInt32(exp2(quantileExactWeighted(0.5)(b, new))) AS half_under_ms_new,
       toUInt32(exp2(quantileExactWeighted(0.95)(b, old))) AS most_under_ms_old, toUInt32(exp2(quantileExactWeighted(0.95)(b, new))) AS most_under_ms_new
FROM (
SELECT month, kind, kb, b, ins, sum(old) AS old, sum(new) AS new FROM (
SELECT month, kind, kb, b, toUInt16(ins) AS ins, n AS old, 0 AS new FROM (
SELECT toYYYYMM(toDateTime(least(created_at, 4294967295))) AS month, kind,
       multiIf(k >= 50, 50, k >= 20, 20, k >= 10, 10, k >= 5, 5, k >= 3, 3, 2) AS kb,
       if(s = 0, 0, toInt8(floor(log2(s))) + 1) AS b, f + 8 AS ins, count() AS n
FROM (
  SELECT created_at, any(kind) AS kind,
         mapValues(minMap(map(transform(relay, (SELECT (groupArray(relay), groupArray(canonical)) FROM (SELECT relay, argMax(canonical, version) AS canonical FROM bigbrotr.relay_canon GROUP BY relay)).1, (SELECT (groupArray(relay), groupArray(canonical)) FROM (SELECT relay, argMax(canonical, version) AS canonical FROM bigbrotr.relay_canon GROUP BY relay)).2, relay),
                              toUnixTimestamp64Milli(first_seen)))) AS ts,
         arrayMin(ts) AS t0, toUInt16(intDiv(t0, 86400000)) AS f,
         arrayFilter(t -> t <= t0 + 604800000, ts) AS w, length(w) AS k, arrayMax(w) - t0 AS s
  FROM bigbrotr.sightings
  WHERE created_at BETWEEN 1798502400 AND 1798675199 AND id BETWEEN unhex('0000000000000000000000000000000000000000000000000000000000000000') AND unhex('ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff')
    AND ins <= toUInt16(20825) AND method IN ('live', 'live_auth') AND src = 0
    AND relay NOT IN (SELECT id FROM bigbrotr.relays WHERE network = 'import')
    AND (true OR (created_at, id) IN (
      SELECT created_at, id FROM bigbrotr.sightings
      WHERE created_at BETWEEN 1798502400 AND 1798675199 AND id BETWEEN unhex('0000000000000000000000000000000000000000000000000000000000000000') AND unhex('ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff')
        AND ins BETWEEN toInt32(toUInt16(20808)) - 8 AND toInt32(toUInt16(20825)) - 7
        AND intDiv(toUnixTimestamp(first_seen), 86400) BETWEEN toInt32(toUInt16(20808)) - 8 AND toInt32(toUInt16(20825)) - 8
        AND method IN ('live', 'live_auth') AND src = 0))
    AND NOT has((SELECT months FROM (SELECT groupUniqArrayArrayIf(JSONExtract(arg, 'Array(UInt32)'), what IN ('months', 'provenance', 'keep')) AS months,
       groupArrayArrayIf(arrayMap(kind -> (kind, toDate(at, 'UTC'), toUInt32(JSONExtractUInt(arg, 'before'))),
                                  JSONExtract(arg, 'kinds', 'Array(UInt16)')), what = 'kind') AS kinds
FROM bigbrotr.prune_log FINAL)),
                multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1,
                        toYYYYMM(toDateTime(least(created_at, 4294967295)))))
  GROUP BY created_at, id
  HAVING f + 8 BETWEEN toUInt16(20808) AND toUInt16(20825) AND k >= 2
)
GROUP BY month, kind, kb, b, ins)
UNION ALL
SELECT toYYYYMM(month) AS month, kind, relays_from AS kb, toInt8(bitCount(under_ms - 1)) AS b, toUInt16(day) + 8 AS ins, 0 AS old, events AS new FROM (
SELECT 1, toDate(intDiv(first, 86400000)) AS day, month, kind,
       roundDown(length(within), [2, 3, 5, 10, 20, 50]) AS relays_from,
       greatest(1, 2 * roundToExp2(arrayMax(within) - first)) AS under_ms, count() AS events
FROM (
  SELECT any(month) AS month, any(kind) AS kind, mapValues(minMap(map(canonical, at_ms))) AS arrivals,
         arrayMin(arrivals) AS first, arrayFilter(at -> at <= first + 604800000, arrivals) AS within
  FROM (
WITH
  (SELECT (groupArray(relay), groupArray(canonical)) FROM (
     SELECT relay, argMax(canonical, version) AS canonical FROM bigbrotr.relay_canon
     WHERE version <= 4294967295 GROUP BY relay)) AS map,
  (SELECT (months, kinds) FROM (SELECT groupUniqArrayArrayIf(JSONExtract(arg, 'Array(UInt32)'), what IN ('months', 'provenance', 'keep')) AS months,
       groupArrayArrayIf(arrayMap(kind -> (kind, toDate(at, 'UTC'), toUInt32(JSONExtractUInt(arg, 'before'))),
                                  JSONExtract(arg, 'kinds', 'Array(UInt16)')), what = 'kind') AS kinds
FROM bigbrotr.prune_log FINAL)) AS gone
SELECT created_at, id, kind, toStartOfMonth(toDateTime(least(created_at, 4294967295), 'UTC')) AS month,
       transform(relay, map.1, map.2, relay) AS canonical, toUnixTimestamp64Milli(first_seen) AS at_ms
FROM bigbrotr.sightings
WHERE created_at BETWEEN 1798502400 AND 1798675199 AND id BETWEEN unhex('0000000000000000000000000000000000000000000000000000000000000000') AND unhex('ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff')
  AND method IN ('live', 'live_auth') AND src = 0
  AND relay NOT IN (SELECT id FROM bigbrotr.relays WHERE network = 'import')
  AND NOT has(gone.1, multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1, toYYYYMM(month)))
  AND NOT arrayExists(k -> k.1 = kind AND created_at < toUnixTimestamp(toDateTime(k.2 + 1, 'UTC'))
                           AND (k.3 = 0 OR toYYYYMM(month) < k.3), gone.2)
  AND (created_at, id) NOT IN (
    SELECT created_at, id FROM bigbrotr.prune_keys
    WHERE created_at BETWEEN 1798502400 AND 1798675199 AND id BETWEEN unhex('0000000000000000000000000000000000000000000000000000000000000000') AND unhex('ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff'))
  -- an arrival is written on its day or just after midnight
  AND (toDate(0) = toDate(0) OR (created_at, id) IN (
    SELECT created_at, id FROM bigbrotr.sightings
    WHERE created_at BETWEEN 1798502400 AND 1798675199
      AND id BETWEEN unhex('0000000000000000000000000000000000000000000000000000000000000000') AND unhex('ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff')
      AND method IN ('live', 'live_auth') AND src = 0
      AND ins BETWEEN toUInt16(toDate(0)) AND toUInt16(toDate(20817)) + 1
      AND toDate(first_seen, 'UTC') BETWEEN toDate(0) AND toDate(20817))))
  GROUP BY created_at, id
  HAVING length(within) >= 2)
WHERE day BETWEEN toDate(20800) AND toDate(20817)
GROUP BY ALL))
GROUP BY month, kind, kb, b, ins)
GROUP BY month, kind, kb ORDER BY events_new DESC, month, kind, kb LIMIT 24
SETTINGS max_threads = 2, max_memory_usage = 3000000000, max_execution_time = 300, max_rows_to_read = 600000000, readonly = 1,
         enable_shared_storage_snapshot_in_query = 1, optimize_aggregation_in_order = 1, log_comment = '3102-reader';

-- 5. What the old count costs: 2, the old side alone.
-- MUST SHOW: the events of 2.
SELECT count() AS rows, sum(n) AS events
FROM (
SELECT toYYYYMM(toDateTime(least(created_at, 4294967295))) AS month, kind,
       multiIf(k >= 50, 50, k >= 20, 20, k >= 10, 10, k >= 5, 5, k >= 3, 3, 2) AS kb,
       if(s = 0, 0, toInt8(floor(log2(s))) + 1) AS b, f + 8 AS ins, count() AS n
FROM (
  SELECT created_at, any(kind) AS kind,
         mapValues(minMap(map(transform(relay, (SELECT (groupArray(relay), groupArray(canonical)) FROM (SELECT relay, argMax(canonical, version) AS canonical FROM bigbrotr.relay_canon GROUP BY relay)).1, (SELECT (groupArray(relay), groupArray(canonical)) FROM (SELECT relay, argMax(canonical, version) AS canonical FROM bigbrotr.relay_canon GROUP BY relay)).2, relay),
                              toUnixTimestamp64Milli(first_seen)))) AS ts,
         arrayMin(ts) AS t0, toUInt16(intDiv(t0, 86400000)) AS f,
         arrayFilter(t -> t <= t0 + 604800000, ts) AS w, length(w) AS k, arrayMax(w) - t0 AS s
  FROM bigbrotr.sightings
  WHERE created_at BETWEEN 1798502400 AND 1798675199 AND id BETWEEN unhex('0000000000000000000000000000000000000000000000000000000000000000') AND unhex('ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff')
    AND ins <= toUInt16(20825) AND method IN ('live', 'live_auth') AND src = 0
    AND relay NOT IN (SELECT id FROM bigbrotr.relays WHERE network = 'import')
    AND (true OR (created_at, id) IN (
      SELECT created_at, id FROM bigbrotr.sightings
      WHERE created_at BETWEEN 1798502400 AND 1798675199 AND id BETWEEN unhex('0000000000000000000000000000000000000000000000000000000000000000') AND unhex('ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff')
        AND ins BETWEEN toInt32(toUInt16(20808)) - 8 AND toInt32(toUInt16(20825)) - 7
        AND intDiv(toUnixTimestamp(first_seen), 86400) BETWEEN toInt32(toUInt16(20808)) - 8 AND toInt32(toUInt16(20825)) - 8
        AND method IN ('live', 'live_auth') AND src = 0))
    AND NOT has((SELECT months FROM (SELECT groupUniqArrayArrayIf(JSONExtract(arg, 'Array(UInt32)'), what IN ('months', 'provenance', 'keep')) AS months,
       groupArrayArrayIf(arrayMap(kind -> (kind, toDate(at, 'UTC'), toUInt32(JSONExtractUInt(arg, 'before'))),
                                  JSONExtract(arg, 'kinds', 'Array(UInt16)')), what = 'kind') AS kinds
FROM bigbrotr.prune_log FINAL)),
                multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1,
                        toYYYYMM(toDateTime(least(created_at, 4294967295)))))
  GROUP BY created_at, id
  HAVING f + 8 BETWEEN toUInt16(20808) AND toUInt16(20825) AND k >= 2
)
GROUP BY month, kind, kb, b, ins)
SETTINGS max_threads = 2, max_memory_usage = 3000000000, max_execution_time = 300, max_rows_to_read = 300000000, readonly = 1,
         enable_shared_storage_snapshot_in_query = 1, optimize_aggregation_in_order = 1, log_comment = '3102-old';

-- 6. What the new count costs: 2, the new side alone.
-- MUST SHOW: the rows and the events of 5.
SELECT count() AS rows, sum(events) AS events
FROM (
SELECT 1, toDate(intDiv(first, 86400000)) AS day, month, kind,
       roundDown(length(within), [2, 3, 5, 10, 20, 50]) AS relays_from,
       greatest(1, 2 * roundToExp2(arrayMax(within) - first)) AS under_ms, count() AS events
FROM (
  SELECT any(month) AS month, any(kind) AS kind, mapValues(minMap(map(canonical, at_ms))) AS arrivals,
         arrayMin(arrivals) AS first, arrayFilter(at -> at <= first + 604800000, arrivals) AS within
  FROM (
WITH
  (SELECT (groupArray(relay), groupArray(canonical)) FROM (
     SELECT relay, argMax(canonical, version) AS canonical FROM bigbrotr.relay_canon
     WHERE version <= 4294967295 GROUP BY relay)) AS map,
  (SELECT (months, kinds) FROM (SELECT groupUniqArrayArrayIf(JSONExtract(arg, 'Array(UInt32)'), what IN ('months', 'provenance', 'keep')) AS months,
       groupArrayArrayIf(arrayMap(kind -> (kind, toDate(at, 'UTC'), toUInt32(JSONExtractUInt(arg, 'before'))),
                                  JSONExtract(arg, 'kinds', 'Array(UInt16)')), what = 'kind') AS kinds
FROM bigbrotr.prune_log FINAL)) AS gone
SELECT created_at, id, kind, toStartOfMonth(toDateTime(least(created_at, 4294967295), 'UTC')) AS month,
       transform(relay, map.1, map.2, relay) AS canonical, toUnixTimestamp64Milli(first_seen) AS at_ms
FROM bigbrotr.sightings
WHERE created_at BETWEEN 1798502400 AND 1798675199 AND id BETWEEN unhex('0000000000000000000000000000000000000000000000000000000000000000') AND unhex('ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff')
  AND method IN ('live', 'live_auth') AND src = 0
  AND relay NOT IN (SELECT id FROM bigbrotr.relays WHERE network = 'import')
  AND NOT has(gone.1, multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1, toYYYYMM(month)))
  AND NOT arrayExists(k -> k.1 = kind AND created_at < toUnixTimestamp(toDateTime(k.2 + 1, 'UTC'))
                           AND (k.3 = 0 OR toYYYYMM(month) < k.3), gone.2)
  AND (created_at, id) NOT IN (
    SELECT created_at, id FROM bigbrotr.prune_keys
    WHERE created_at BETWEEN 1798502400 AND 1798675199 AND id BETWEEN unhex('0000000000000000000000000000000000000000000000000000000000000000') AND unhex('ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff'))
  -- an arrival is written on its day or just after midnight
  AND (toDate(0) = toDate(0) OR (created_at, id) IN (
    SELECT created_at, id FROM bigbrotr.sightings
    WHERE created_at BETWEEN 1798502400 AND 1798675199
      AND id BETWEEN unhex('0000000000000000000000000000000000000000000000000000000000000000') AND unhex('ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff')
      AND method IN ('live', 'live_auth') AND src = 0
      AND ins BETWEEN toUInt16(toDate(0)) AND toUInt16(toDate(20817)) + 1
      AND toDate(first_seen, 'UTC') BETWEEN toDate(0) AND toDate(20817))))
  GROUP BY created_at, id
  HAVING length(within) >= 2)
WHERE day BETWEEN toDate(20800) AND toDate(20817)
GROUP BY ALL)
SETTINGS max_threads = 2, max_memory_usage = 3000000000, max_execution_time = 300, max_rows_to_read = 300000000, readonly = 1,
         enable_shared_storage_snapshot_in_query = 1, optimize_aggregation_in_order = 1, log_comment = '3102-new';

-- 7. What each of them took, a minute later (the log is written with a delay). Small: it reads the log of today.
-- MUST SHOW: 3102-new takes no more CPU than 3102-old by more than a tenth, and no more memory; I measured 3.1 s for each.
SELECT log_comment, type, read_rows, formatReadableSize(memory_usage) AS memory, query_duration_ms,
       round(ProfileEvents['OSCPUVirtualTimeMicroseconds'] / 1000000, 1) AS cpu_s, exception_code
FROM system.query_log
WHERE event_date >= today() - 1 AND type != 'QueryStart' AND log_comment LIKE '3102-%'
ORDER BY event_time
SETTINGS max_threads = 2, max_memory_usage = 1000000000, max_execution_time = 60, readonly = 1;
