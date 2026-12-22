-- The coverage of each created_at month that a req or neg session asked which ended on {d1} to {d2}, per relay, access
-- and method, from all its closed sessions up to {d2} (docs/spec/statistics.md#coverage). {since}: the oldest
-- created_at that history asks for.
INSERT INTO coverage_month_next
WITH
  toDateTime64(toDate({d1:UInt16}), 3, 'UTC') AS day_from,
  toDateTime64(toDate({d2:UInt16}) + 1, 3, 'UTC') AS cut,
  dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS canonical,
  read AS (
    SELECT canonical AS r, access, method, t_from, t_to, toString(status) AS st, ended >= day_from AS due,
           -- 2106-02, which holds the last second of a DateTime, is the last month of every table
           toStartOfMonth(toDate(toUInt16(least(intDiv(JSONExtractUInt(filter, 'since'), 86400), 49709)))) AS asked_from,
           toDate(toUInt16(if(JSONHas(filter, 'until'), least(intDiv(JSONExtractUInt(filter, 'until'), 86400), 49709),
                              49709))) AS asked_to,
           JSONExtract(filter, 'kept', 'Array(Tuple(UInt16, UInt16))') AS kept,
           -- with a list of kept kinds, the skipped ones are the kinds between its runs
           if(JSONHas(filter, 'kept'),
              arrayFilter(r -> r.1 <= r.2, arrayMap((a, b) -> (a, b), arrayPushFront(arrayMap(r -> r.2 + 1, kept), 0),
                                                    arrayPushBack(arrayMap(r -> r.1 - 1, kept), 65535))),
              JSONExtract(filter, 'skipped', 'Array(Tuple(UInt16, UInt16))')) AS skipped
    FROM sessions FINAL
    WHERE method IN ('req', 'neg') AND status != 'open' AND ended < cut
      AND canonical IN (SELECT canonical FROM sessions
                        WHERE method IN ('req', 'neg') AND status != 'open' AND ended >= day_from AND ended < cut)),
  -- the written window of each session, cut to each month that it asked: [a, b), empty when b <= a
  parts AS (
    SELECT r, access, method, st, due, skipped,
           greatest(0, dateDiff('month', asked_from, asked_to) + 1) AS n,
           addMonths(asked_from, arrayJoin(range(toUInt32(n)))) AS month,
           toUInt64(toUInt16(month)) * 86400 AS m_from, toUInt64(toUInt16(addMonths(month, 1))) * 86400 AS m_to,
           greatest(t_from, m_from) AS a, least(t_to, m_to) AS b
    FROM read),
  months AS (
    SELECT r, access, method, month, any(m_from) AS m_from, any(m_to) AS m_to,
           sum(greatest(0, toInt64(b) - toInt64(greatest(a, reach)))) AS covered_s,
           groupUniqArrayArrayIf(skipped, a < b) AS runs,
           sumMap(map(st, toUInt32(1))) AS statuses
    FROM (
      SELECT *, max(b) OVER (PARTITION BY r, access, method, month ORDER BY a, b
                             ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) AS reach
      FROM parts)
    GROUP BY r, access, method, month
    HAVING max(due)),
  -- a kind is skipped in a month when one of its sessions skipped it: the runs cut at every end of one, then joined
  joined AS (
    SELECT *, arraySort(arrayDistinct(arrayConcat(runs.1, arrayMap(k -> k + 1, runs.2)))) AS ends,
           arrayFilter(k -> arrayExists(run -> run.1 <= k.1 AND k.2 <= run.2, runs),
                       arrayMap((x, y) -> (x, y - 1), arrayPopBack(ends), arrayPopFront(ends))) AS parts,
           arrayMap(g -> (g[1].1, g[-1].2),
                    arraySplit((k, before) -> k.1 != before.2 + 1, parts,
                               arrayPopBack(arrayPushFront(parts, parts[1])))) AS kinds
    FROM months)
SELECT r, toYYYYMM(month), access, method, covered_s,
       greatest(0, toInt64(least(m_to, toUInt64(toUnixTimestamp(cut))))
                   - toInt64(least(greatest(m_from, {since:UInt64}), m_to))),
       kinds, statuses, {d2:UInt16}
FROM joined
