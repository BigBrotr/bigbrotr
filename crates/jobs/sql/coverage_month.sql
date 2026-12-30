-- The coverage of each created_at month that a req or neg session of the insert days {d1} to {d2} asked, per relay, access
-- and method: its row that stands and these sessions. {since}: the oldest created_at that history asks for. {lo}, {hi} and
-- {every}: as in coverage_span.sql (docs/spec/statistics.md#coverage).
INSERT INTO coverage_month_slice
WITH
  -- windows that overlap or touch as one, as in coverage_span.sql; no window gives (0, 0), which is taken out
  (starts, ends) -> arrayFilter(w -> w.1 < w.2, arrayZip(
    arrayPushFront(arrayFilter((a, b) -> a > b, arrayPopFront(starts), arrayPopBack(ends)), starts[1]),
    arrayPushBack(arrayFilter((b, a) -> a > b, arrayPopBack(ends), arrayPopFront(starts)), ends[-1]))) AS made_one,
  read AS (
    SELECT dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r, access, method, t_from, t_to,
           toString(status) AS st, ins AS day,
           -- 2106-02, which holds the last second of a DateTime, is the last month of every table
           toStartOfMonth(toDate(toUInt16(least(intDiv(JSONExtractUInt(filter, 'since'), 86400), 49709)))) AS asked_from,
           toDate(toUInt16(least(intDiv(JSONExtractUInt(filter, 'until'), 86400), 49709))) AS asked_to,
           greatest(0, dateDiff('month', asked_from, asked_to) + 1) AS n,
           JSONExtract(filter, 'kept', 'Array(Tuple(UInt16, UInt16))') AS kept,
           -- with a list of kept kinds, the skipped ones are the kinds between its runs
           if(JSONHas(filter, 'kept'),
              arrayFilter(r -> r.1 <= r.2, arrayZip(arrayPushFront(arrayMap(r -> r.2 + 1, kept), 0),
                                                    arrayPushBack(arrayMap(r -> r.1 - 1, kept), 65535))),
              JSONExtract(filter, 'skipped', 'Array(Tuple(UInt16, UInt16))')) AS skipped
    -- as in coverage_span.sql; the row of an insert that was sent twice counts once
    FROM sessions
    WHERE ins BETWEEN {d1:UInt16} AND {d2:UInt16} AND method IN ('req', 'neg') AND status != 'open'
      AND JSONHas(filter, 'until') AND NOT JSONExtractBool(filter, 'present')
      AND r BETWEEN {lo:UInt32} AND {hi:UInt32}
    LIMIT 1 BY id),
  -- the written window of each session, cut to each month that it asked: [a, b), empty when b <= a
  asked AS (
    SELECT r, access, method, st, day,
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
  -- the covered windows and the statuses of each cell; the row that stands counts its sessions, so the same days once more
  -- count nothing twice
  cells AS (
    SELECT r, access, method, month, day, is_row, a, b, if(is_row OR day > counted, statuses, map()) AS statuses
    FROM (
      SELECT *, maxIf(day, is_row) OVER (PARTITION BY r, access, method, month) AS counted
      FROM (
        SELECT r, access, method, month, day, false AS is_row, a, b, map(st, toUInt32(1)) AS statuses FROM asked
        UNION ALL
        SELECT r, access, method, month, as_of, true, 0, 0, CAST(statuses, 'Map(String, UInt32)') FROM stands
        UNION ALL
        SELECT r, access, method, month, as_of, true, w.1, w.2, map() FROM stands ARRAY JOIN windows AS w))),
  -- the sets of skipped kinds of each cell: those of its row and of the sessions that covered some of the month, each once
  -- and not beside each session. A run is one number, its first kind times 65536 and its last one
  sets AS (
    SELECT r, access, method, month, arrayMap(k -> toUInt32(k.1 * 65536 + k.2), skipped) AS runs
    FROM (
      SELECT r, access, method, skipped,
             groupUniqArrayArray(arrayFilter(m -> greatest(t_from, toUInt64(toUInt16(m)) * 86400)
                                                  < least(t_to, toUInt64(toUInt16(addMonths(m, 1))) * 86400),
                                             arrayMap(i -> addMonths(asked_from, i), range(toUInt32(n))))) AS months
      FROM read
      GROUP BY r, access, method, skipped)
    ARRAY JOIN months AS month
    UNION ALL
    SELECT r, access, method, month, arrayMap(k -> toUInt32(k.1 * 65536 + k.2), kinds_skipped) FROM stands)
SELECT r, toYYYYMM(month), access, method,
       made_one(arraySort(groupArrayIf(a, a < b)), arraySort(groupArrayIf(b, a < b))) AS windows,
       arraySum(w -> w.2 - w.1, windows),
       if((greatest(toUInt64(toUInt16(month)) * 86400, {since:UInt64}) AS asked_from)
            < (least(toUInt64(toUInt16(addMonths(month, 1))), toUInt64(max(day)) + 1) * 86400 AS asked_to),
          asked_to - asked_from, 0),
       -- a kind is skipped in a month when one of its sessions skipped it: the union of their runs
       arrayMap(k -> (k.1, k.2 - 1), made_one(arraySort(arrayMap(k -> intDiv(k, 65536), groupUniqArrayArray(runs) AS kinds)),
                                              arraySort(arrayMap(k -> k % 65536 + 1, kinds)))),
       sumMap(statuses), max(day)
FROM (
  SELECT r, access, method, month, day, is_row, a, b, statuses, CAST([], 'Array(UInt32)') AS runs FROM cells
  UNION ALL
  SELECT r, access, method, month, 0, true, 0, 0, map(), runs FROM sets)
GROUP BY r, access, method, month
HAVING max(NOT is_row)
-- a state of these arrays costs more to write out and read than to count again: a part that does not fit is cut by relay
SETTINGS max_bytes_before_external_group_by = 0, max_bytes_ratio_before_external_group_by = 0,
         max_block_size = 256  -- a set of kinds in each row
