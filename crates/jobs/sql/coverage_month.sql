-- The coverage of each created_at month that a req or neg session asked which ended on {d1} to {d2}, per relay, access
-- and method, from all its closed sessions up to {d2} (docs/spec/statistics.md#coverage). The day of a cell is the last on
-- which such a session ended, so a run of several days writes the cells of one day at a time. {since}: the oldest created_at
-- that history asks for.
INSERT INTO coverage_month_next
WITH
  toDateTime64(toDate({d1:UInt16}), 3, 'UTC') AS day_from,
  toDateTime64(toDate({d2:UInt16}) + 1, 3, 'UTC') AS cut,
  dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS canonical,
  read AS (
    SELECT canonical AS r, access, method, t_from, t_to, toString(status) AS st, toUInt16(toDate(ended, 'UTC')) AS day,
           -- 2106-02, which holds the last second of a DateTime, is the last month of every table
           toStartOfMonth(toDate(toUInt16(least(intDiv(JSONExtractUInt(filter, 'since'), 86400), 49709)))) AS asked_from,
           toDate(toUInt16(least(intDiv(JSONExtractUInt(filter, 'until'), 86400), 49709))) AS asked_to,
           JSONExtract(filter, 'kept', 'Array(Tuple(Int64, Int64))') AS kept,
           -- with a list of kept kinds, the skipped ones are the kinds between its runs
           if(JSONHas(filter, 'kept'),
              arrayFilter(r -> r.1 <= r.2, arrayZip(arrayPushFront(arrayMap(r -> r.2 + 1, kept), 0),
                                                    arrayPushBack(arrayMap(r -> r.1 - 1, kept), 65535))),
              JSONExtract(filter, 'skipped', 'Array(Tuple(Int64, Int64))')) AS skipped
    FROM sessions FINAL
    -- the events before the EOSE of a live REQ have a req session with no until, which asked no window
    WHERE method IN ('req', 'neg') AND status != 'open' AND ended < cut AND JSONHas(filter, 'until')
      AND canonical IN (SELECT canonical FROM sessions
                        WHERE method IN ('req', 'neg') AND status != 'open' AND ended >= day_from AND ended < cut)),
  -- the written window of each session, cut to each month that it asked: [a, b), empty when b <= a
  parts AS (
    SELECT r, access, method, st, day, skipped,
           greatest(0, dateDiff('month', asked_from, asked_to) + 1) AS n,
           addMonths(asked_from, arrayJoin(range(toUInt32(n)))) AS month,
           toUInt64(toUInt16(month)) * 86400 AS m_from, toUInt64(toUInt16(addMonths(month, 1))) * 86400 AS m_to,
           greatest(t_from, m_from) AS a, least(t_to, m_to) AS b
    FROM read),
  months AS (
    SELECT r, access, method, month, max(day) AS last,
           greatest(any(m_from), {since:UInt64}) AS w_from,
           least(any(m_to), (toUInt64(last) + 1) * 86400) AS w_to,
           sum(greatest(0, toInt64(b) - toInt64(greatest(a, reach)))) AS covered_s,
           groupUniqArrayArrayIf(skipped, a < b) AS runs,
           sumMap(map(st, toUInt32(1))) AS statuses
    FROM (
      SELECT *, max(b) OVER (PARTITION BY r, access, method, month ORDER BY a, b
                             ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) AS reach
      FROM parts)
    GROUP BY r, access, method, month
    HAVING last >= {d1:UInt16})
SELECT r, toYYYYMM(month), access, method, covered_s, if(w_from < w_to, w_to - w_from, 0),
       -- a kind is skipped in a month when one of its sessions skipped it: the union of their runs
       arrayFold((acc, k) -> if(notEmpty(acc) AND k.1 <= acc[-1].2 + 1,
                                arrayPushBack(arrayPopBack(acc), (acc[-1].1, greatest(acc[-1].2, k.2))),
                                arrayPushBack(acc, k)),
                 arraySort(runs), CAST([], 'Array(Tuple(Int64, Int64))')),
       statuses, last
FROM months
