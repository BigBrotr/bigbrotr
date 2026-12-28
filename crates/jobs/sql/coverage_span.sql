-- The coverage of each relay, access and method with a req or neg session of the insert days {d1} to {d2}: its row that
-- stands and these sessions; of every row when months were removed on those days. For the canonical relays {lo} to {hi}.
-- {every}: a rebuild, which takes the insert days in order, a range at a time, and no row but those that it wrote
-- (docs/spec/statistics.md#coverage).
INSERT INTO coverage_span_slice
WITH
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
  -- the covered windows
  won AS (
    SELECT r, access, method, skipped, w.1 AS a, w.2 AS b
    FROM (
      SELECT r, access, method, skipped, t_from, t_to FROM read WHERE t_from < t_to
      UNION ALL
      SELECT r, access, method, s.3, s.1, s.2 FROM stands ARRAY JOIN spans AS s)
    ARRAY JOIN arrayFilter(w -> w.1 < w.2, arrayMap(k -> (greatest(t_from, k.1), least(t_to, k.2)), kept_time)) AS w),
  -- the sets of skipped kinds of the windows that hold each second from x to the next x. The windows are counted at
  -- their ends, not compared with each other, so the memory grows with their number and not with its square
  ends AS (
    SELECT r, access, method, x, any(active) AS sets
    FROM (
      SELECT r, access, method, end.1 AS x,
             sumMap([skipped], [toInt32(end.2)]) OVER (PARTITION BY r, access, method ORDER BY x).1 AS active
      FROM won ARRAY JOIN [(a, 1), (b, -1)] AS end)
    GROUP BY r, access, method, x),
  -- a kind is skipped in a stretch when each window that holds it skipped the kind
  stretches AS (
    SELECT r, access, method, x, y,
           arraySort(arrayDistinct(arrayConcat(arrayFlatten(sets).1, arrayMap(k -> k + 1, arrayFlatten(sets).2)))) AS ends,
           arrayFilter(k -> arrayAll(one -> arrayExists(run -> run.1 <= k.1 AND k.2 <= run.2, one), sets),
                       arrayMap((x, y) -> (x, y - 1), arrayPopBack(ends), arrayPopFront(ends))) AS parts,
           arrayMap(g -> (g[1].1, g[-1].2),
                    arraySplit((k, before) -> k.1 != before.2 + 1, parts,
                               arrayPopBack(arrayPushFront(parts, parts[1])))) AS skipped
    FROM (SELECT *, leadInFrame(x) OVER (PARTITION BY r, access, method ORDER BY x
                                         ROWS BETWEEN CURRENT ROW AND 1 FOLLOWING) AS y FROM ends)
    WHERE notEmpty(sets)),
  -- a stretch that begins where the one before it ends, with the same kinds, is the same span
  joined AS (
    SELECT r, access, method, min(x) AS a, max(y) AS b, any(skipped) AS skipped
    FROM (
      SELECT *, sum(is_new) OVER (PARTITION BY r, access, method ORDER BY x ROWS UNBOUNDED PRECEDING) AS span
      FROM (
        SELECT *, (lagInFrame(y) OVER before, lagInFrame(skipped) OVER before) != (x, skipped) AS is_new
        FROM stretches
        WINDOW before AS (PARTITION BY r, access, method ORDER BY x ROWS BETWEEN 1 PRECEDING AND CURRENT ROW)))
    GROUP BY r, access, method, span),
  -- the asked window of each session that covered less, with its status; those of one status that overlap or touch are one
  failed AS (
    SELECT r, access, method, st, min(a) AS a, max(b) AS b
    FROM (
      SELECT *, sum(a > reach) OVER (PARTITION BY r, access, method, st ORDER BY a, b ROWS UNBOUNDED PRECEDING) AS window
      FROM (
        SELECT *, max(b) OVER (PARTITION BY r, access, method, st ORDER BY a, b
                               ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) AS reach
        FROM (
          SELECT r, access, method, st, since AS a, until AS b FROM read WHERE since < t_from OR t_to < until
          UNION ALL
          SELECT r, access, method, toString(f.3), f.1, f.2 FROM stands ARRAY JOIN failed AS f)))
    GROUP BY r, access, method, st, window)
SELECT r, access, method, arraySort(groupArrayArray(spans)),
       -- a saturated second is in a covered window, so in a span but for a removed month
       arraySort(arrayFilter(x -> arrayExists(k -> k.1 <= x AND x < k.2, kept_time), groupUniqArrayArray(full))),
       arraySort(groupArrayArray(failed)), {d2:UInt16}
FROM (
  SELECT r, access, method, [(a, b, skipped)] AS spans, CAST([], 'Array(UInt64)') AS full,
         CAST([], 'Array(Tuple(UInt64, UInt64, String))') AS failed
  FROM joined
  UNION ALL
  SELECT r, access, method, [], full, [] FROM read
  UNION ALL
  SELECT r, access, method, [], holes, [] FROM stands
  UNION ALL
  SELECT r, access, method, [], [], [(a, b, st)] FROM failed)
GROUP BY r, access, method
-- a state of these arrays costs more to write out and read than to count again: a part that does not fit is cut by relay
SETTINGS max_bytes_before_external_group_by = 0, max_bytes_ratio_before_external_group_by = 0
