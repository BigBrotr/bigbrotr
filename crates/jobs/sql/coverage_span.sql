-- The coverage of each relay, access and method with a req or neg session of the insert days {d1} to {d2}: its row that
-- stands and these sessions; of every row when months were removed on those days. For the canonical relays {lo} to {hi}.
-- {every}: a rebuild, which takes the insert days in order, a range at a time, and no row but those that it wrote
-- (docs/spec/statistics.md#coverage).
INSERT INTO coverage_span_slice
WITH
  -- windows that overlap or touch as one, from their starts and their ends, each in order: one ends and the next begins where
  -- start n + 1 is after end n. No window stands beside another one, and no order of equal windows counts
  (starts, ends) -> arrayZip(
    arrayPushFront(arrayFilter((a, b) -> a > b, arrayPopFront(starts), arrayPopBack(ends)), starts[1]),
    arrayPushBack(arrayFilter((b, a) -> a > b, arrayPopBack(ends), arrayPopFront(starts)), ends[-1])) AS made_one,
  toDateTime64(toDate({d1:UInt16}), 3, 'UTC') AS day_from,
  toDateTime64(toDate({d2:UInt16}) + 1, 3, 'UTC') AS cut,
  read AS (
    SELECT dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r, access, method, t_from, t_to,
           toString(status) AS st,
           JSONExtractUInt(filter, 'since') AS since,
           -- the filter names the last second asked
           least(JSONExtractUInt(filter, 'until'), 18446744073709551614) + 1 AS until,
           JSONExtract(filter, 'kept', 'Array(Tuple(UInt16, UInt16))') AS kept,
           -- with a list of kept kinds, the skipped ones are the kinds between its runs
           if(JSONHas(filter, 'kept'),
              arrayFilter(r -> r.1 <= r.2, arrayZip(arrayPushFront(arrayMap(r -> r.2 + 1, kept), 0),
                                                    arrayPushBack(arrayMap(r -> r.1 - 1, kept), 65535))),
              JSONExtract(filter, 'skipped', 'Array(Tuple(UInt16, UInt16))')) AS skipped,
           arrayFilter(x -> t_from <= x AND x < t_to,
                       JSONExtract(filter, 'saturated',
                                   'Array(Tuple(second UInt64, kinds Array(UInt16)))').second) AS full
    -- only the last row of a session is not open, so no FINAL; the events before the EOSE of a live REQ have a req session
    -- with no until, which asked no window
    FROM sessions
    WHERE ins BETWEEN {d1:UInt16} AND {d2:UInt16} AND method IN ('req', 'neg') AND status != 'open'
      AND JSONHas(filter, 'until') AND NOT JSONExtractBool(filter, 'present')
      AND r BETWEEN {lo:UInt32} AND {hi:UInt32}),
  stands AS (
    SELECT relay AS r, access, method, spans, holes, failed
    FROM (SELECT * FROM coverage_span WHERE NOT {every:Bool} UNION ALL SELECT * FROM coverage_span_next)
    WHERE relay BETWEEN {lo:UInt32} AND {hi:UInt32}
      AND (relay IN (SELECT r FROM read)
           OR (SELECT count() FROM prune_log FINAL
               WHERE what IN ('months', 'provenance', 'keep') AND at >= day_from AND at < cut) > 0)
    ORDER BY as_of DESC LIMIT 1 BY r, access, method),
  -- the time outside of the removed months: no span holds any of them
  (SELECT arraySort(groupArray((
            multiIf(m = 0, 0, m = 1, 2208988800, toUInt64(toUInt16(first)) * 86400),
            multiIf(m = 0, 1577836800, m = 1, 18446744073709551615, toUInt64(toUInt16(addMonths(first, 1))) * 86400))))
   FROM (SELECT DISTINCT arrayJoin(JSONExtract(arg, 'Array(UInt32)')) AS m,
                         makeDate(intDiv(m, 100), m % 100, 1) AS first
         FROM prune_log FINAL WHERE what IN ('months', 'provenance', 'keep'))) AS removed,
  arrayFilter(k -> k.1 < k.2, arrayZip(arrayPushFront(removed.2, toUInt64(0)),
                                       arrayPushBack(removed.1, 18446744073709551615))) AS kept_time,
  -- each set of skipped kinds with its covered windows. A set can be 2,000 runs, so it stands once for a relay and not with
  -- each session
  sets AS (
    SELECT r, access, method, skipped, sipHash128(skipped) AS id,
           made_one(arraySort(groupArray(t_from)), arraySort(groupArray(t_to))) AS windows
    FROM (
      SELECT r, access, method, skipped, t_from, t_to FROM read WHERE t_from < t_to
      UNION ALL
      SELECT r, access, method, s.3, s.1, s.2 FROM stands ARRAY JOIN spans AS s)
    GROUP BY r, access, method, skipped),
  -- the sets that cover each stretch of time, by their ids: they are counted at the ends of their windows, in the order of
  -- time, so one list goes along and no set stands beside another one
  stretches AS (
    SELECT r, access, method, active, groupArray((x, y)) AS windows
    FROM (
      SELECT r, access, method, x, sumMap([id], [step]) OVER (PARTITION BY r, access, method ORDER BY x).1 AS active,
             leadInFrame(x) OVER (PARTITION BY r, access, method ORDER BY x ROWS BETWEEN CURRENT ROW AND 1 FOLLOWING) AS y
      FROM (
        SELECT r, access, method, id, greatest(w.1, k.1) AS a, least(w.2, k.2) AS b
        FROM sets ARRAY JOIN windows AS w ARRAY JOIN kept_time AS k
        WHERE a < b)
      ARRAY JOIN [a, b] AS x, [1, -1] AS step)
    WHERE x < y AND notEmpty(active)
    GROUP BY r, access, method, active),
  -- a kind is skipped in a stretch when each set that covers it skips the kind: it is in a gap between all the kinds that
  -- they ask. The first asked run of a set begins at 0 and the last one ends at 65536, empty where the set skips these ends.
  -- Then the stretches with the same skipped kinds are the spans
  covered AS (
    SELECT r, access, method, skipped,
           made_one(arraySort(groupArrayArray(windows.1)), arraySort(groupArrayArray(windows.2))) AS windows
    FROM (
      SELECT r, access, method, groupArrayArray(s.once) AS windows,
             arraySort(groupArrayArray(arrayPushFront(arrayMap(k -> k.2 + 1, k.skipped), 0))) AS starts,
             arraySort(groupArrayArray(arrayPushBack(arrayMap(k -> toUInt32(k.1), k.skipped), 65536))) AS ends,
             CAST(arrayMap(k -> (k.1, k.2 - 1),
                           arrayFilter(k -> k.1 < k.2, arrayZip(arrayPopBack(ends), arrayPopFront(starts)))),
                  'Array(Tuple(UInt16, UInt16))') AS skipped
      -- the windows go with the first id alone, not with each
      FROM (SELECT r, access, method, active, id, once
            FROM stretches ARRAY JOIN active AS id, arrayResize([windows], length(active)) AS once) AS s
      INNER JOIN (SELECT r, access, method, id, skipped FROM sets) AS k USING (r, access, method, id)
      GROUP BY r, access, method, active)
    GROUP BY r, access, method, skipped),
  -- the asked window of each session that covered less, with its status; those of one status that overlap or touch are one
  failed AS (
    SELECT r, access, method, st, made_one(arraySort(groupArray(a)), arraySort(groupArray(b))) AS windows
    FROM (
      SELECT r, access, method, st, since AS a, until AS b FROM read WHERE since < t_from OR t_to < until
      UNION ALL
      SELECT r, access, method, toString(f.3), f.1, f.2 FROM stands ARRAY JOIN failed AS f)
    GROUP BY r, access, method, st)
SELECT r, access, method, arraySort(groupArrayArray(spans)),
       arraySort(groupUniqArrayArray(full)),
       arraySort(groupArrayArray(failed)), {d2:UInt16}
FROM (
  -- a row for each window and each second: a lambda over them would copy the array that it uses for all of them at once
  SELECT r, access, method, [(w.1, w.2, skipped)] AS spans, CAST([], 'Array(UInt64)') AS full,
         CAST([], 'Array(Tuple(UInt64, UInt64, String))') AS failed
  FROM covered ARRAY JOIN windows AS w
  UNION ALL
  -- a saturated second is in a covered window, so in a span but for a removed month. i is 0 for a session with none, which
  -- gives the relay its row
  SELECT r, access, method, [], if(i > 0 AND arrayExists(k -> k.1 <= x AND x < k.2, kept_time), [x], []), []
  FROM (SELECT r, access, method, full FROM read UNION ALL SELECT r, access, method, holes FROM stands)
  LEFT ARRAY JOIN full AS x, arrayEnumerate(full) AS i
  UNION ALL
  SELECT r, access, method, [], [], [(w.1, w.2, st)] FROM failed ARRAY JOIN windows AS w)
GROUP BY r, access, method
-- a state of these arrays costs more to write out and read than to count again: a part that does not fit is cut by relay
SETTINGS max_bytes_before_external_group_by = 0, max_bytes_ratio_before_external_group_by = 0,
         max_block_size = 256, max_joined_block_size_rows = 256  -- a set of kinds in each row
