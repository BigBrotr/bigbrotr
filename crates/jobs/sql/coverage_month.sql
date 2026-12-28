-- The coverage of each created_at month that a req or neg session of the insert days {d1} to {d2} asked, per relay, access
-- and method: its row that stands and these sessions. {since}: the oldest created_at that history asks for. {lo}, {hi} and
-- {every}: as in coverage_span.sql (docs/spec/statistics.md#coverage).
INSERT INTO coverage_month_slice
WITH
  read AS (
    SELECT dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r, access, method, t_from, t_to,
           toString(status) AS st, ins AS day,
           -- 2106-02, which holds the last second of a DateTime, is the last month of every table
           toStartOfMonth(toDate(toUInt16(least(intDiv(JSONExtractUInt(filter, 'since'), 86400), 49709)))) AS asked_from,
           toDate(toUInt16(least(intDiv(JSONExtractUInt(filter, 'until'), 86400), 49709))) AS asked_to,
           JSONExtract(filter, 'kept', 'Array(Tuple(Int64, Int64))') AS kept,
           -- with a list of kept kinds, the skipped ones are the kinds between its runs
           if(JSONHas(filter, 'kept'),
              arrayFilter(r -> r.1 <= r.2, arrayZip(arrayPushFront(arrayMap(r -> r.2 + 1, kept), 0),
                                                    arrayPushBack(arrayMap(r -> r.1 - 1, kept), 65535))),
              JSONExtract(filter, 'skipped', 'Array(Tuple(Int64, Int64))')) AS skipped
    -- as in coverage_span.sql; the row of an insert that was sent twice counts once
    FROM sessions
    WHERE ins BETWEEN {d1:UInt16} AND {d2:UInt16} AND method IN ('req', 'neg') AND status != 'open'
      AND JSONHas(filter, 'until') AND NOT JSONExtractBool(filter, 'present')
      AND r BETWEEN {lo:UInt32} AND {hi:UInt32}
    LIMIT 1 BY id),
  -- the written window of each session, cut to each month that it asked: [a, b), empty when b <= a
  asked AS (
    SELECT r, access, method, st, day, skipped,
           greatest(0, dateDiff('month', asked_from, asked_to) + 1) AS n,
           addMonths(asked_from, arrayJoin(range(toUInt32(n)))) AS month,
           greatest(t_from, toUInt64(toUInt16(month)) * 86400) AS a,
           least(t_to, toUInt64(toUInt16(addMonths(month, 1))) * 86400) AS b
    FROM read),
  stands AS (
    SELECT relay AS r, access, method, makeDate(intDiv(m, 100), m % 100, 1) AS month, windows, kinds_skipped, statuses, as_of
    FROM (SELECT * EXCEPT month, month AS m FROM coverage_month WHERE NOT {every:Bool}
          UNION ALL SELECT * EXCEPT month, month AS m FROM coverage_month_next)
    WHERE (relay, m) IN (SELECT r, toYYYYMM(month) FROM asked)
    ORDER BY as_of DESC LIMIT 1 BY r, m, access, method),
  -- the covered windows, the skipped kinds and the statuses of each cell; the row that stands counts its sessions, so the
  -- same days once more count nothing twice
  cells AS (
    SELECT r, access, method, month, day, is_row, a, b, skipped, if(is_row OR day > counted, statuses, map()) AS statuses
    FROM (
      SELECT *, maxIf(day, is_row) OVER (PARTITION BY r, access, method, month) AS counted
      FROM (
        SELECT r, access, method, month, day, false AS is_row, a, b, if(a < b, skipped, []) AS skipped,
               map(st, toUInt32(1)) AS statuses
        FROM asked
        UNION ALL
        SELECT r, access, method, month, as_of, true, 0, 0, kinds_skipped, CAST(statuses, 'Map(String, UInt32)') FROM stands
        UNION ALL
        SELECT r, access, method, month, as_of, true, w.1, w.2, [], map() FROM stands ARRAY JOIN windows AS w))),
  -- the windows that overlap or touch are one: found in their order, with no array of them in another array
  merged AS (
    SELECT r, access, method, month, max(day) AS last, max(NOT is_row) AS is_asked, minIf(a, a < b) AS t_from,
           maxIf(b, a < b) AS t_to, groupUniqArrayArray(skipped) AS runs, sumMap(statuses) AS n
    FROM (
      SELECT *, sum(is_new) OVER (PARTITION BY r, access, method, month ORDER BY a, b ROWS UNBOUNDED PRECEDING) AS window
      FROM (
        SELECT *, a < b AND a > maxIf(b, a < b) OVER (PARTITION BY r, access, method, month ORDER BY a, b
                                                      ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) AS is_new
        FROM cells))
    GROUP BY r, access, method, month, window)
SELECT r, toYYYYMM(month), access, method, arraySort(groupArrayIf((t_from, t_to), t_from < t_to)) AS windows,
       arraySum(w -> w.2 - w.1, windows),
       if((greatest(toUInt64(toUInt16(month)) * 86400, {since:UInt64}) AS asked_from)
            < (least(toUInt64(toUInt16(addMonths(month, 1))), toUInt64(max(last)) + 1) * 86400 AS asked_to),
          asked_to - asked_from, 0),
       -- a kind is skipped in a month when one of its sessions skipped it: the union of their runs
       arrayFold((acc, k) -> if(notEmpty(acc) AND k.1 <= acc[-1].2 + 1,
                                arrayPushBack(arrayPopBack(acc), (acc[-1].1, greatest(acc[-1].2, k.2))),
                                arrayPushBack(acc, k)),
                 arraySort(groupUniqArrayArray(runs)), CAST([], 'Array(Tuple(Int64, Int64))')),
       sumMap(n), max(last)
FROM merged
GROUP BY r, access, method, month
HAVING max(is_asked)
-- a state of these arrays costs more to write out and read than to count again: a part that does not fit is cut by relay
SETTINGS max_bytes_before_external_group_by = 0, max_bytes_ratio_before_external_group_by = 0
