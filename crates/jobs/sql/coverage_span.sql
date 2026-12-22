-- The coverage of each relay, access and method with a req or neg session that ended on {d1} to {d2}, from all its
-- closed sessions up to {d2}; of every relay when months were removed on those days. One slice {r1} to {r2} of the
-- canonical relays (docs/spec/statistics.md#coverage).
INSERT INTO coverage_span_slice
WITH
  toDateTime64(toDate({d1:UInt16}), 3, 'UTC') AS day_from,
  toDateTime64(toDate({d2:UInt16}) + 1, 3, 'UTC') AS cut,
  dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS canonical,
  read AS (
    SELECT canonical AS r, access, method, t_from, t_to, toString(status) AS st,
           JSONExtractUInt(filter, 'since') AS since,
           -- the filter names the last second asked; one with no until asks up to the end of time
           if(JSONHas(filter, 'until'), least(JSONExtractUInt(filter, 'until'), 18446744073709551614) + 1,
              18446744073709551615) AS until,
           JSONExtract(filter, 'kept', 'Array(Tuple(UInt16, UInt16))') AS kept,
           -- with a list of kept kinds, the skipped ones are the kinds between its runs
           if(JSONHas(filter, 'kept'),
              arrayFilter(r -> r.1 <= r.2, arrayZip(arrayPushFront(arrayMap(r -> r.2 + 1, kept), 0),
                                                    arrayPushBack(arrayMap(r -> r.1 - 1, kept), 65535))),
              JSONExtract(filter, 'skipped', 'Array(Tuple(UInt16, UInt16))')) AS skipped,
           arrayFilter(x -> t_from <= x AND x < t_to,
                       JSONExtract(filter, 'saturated',
                                   'Array(Tuple(second UInt64, kinds Array(UInt16)))').second) AS full
    FROM sessions FINAL
    WHERE method IN ('req', 'neg') AND status != 'open' AND ended < cut
      AND canonical BETWEEN {r1:UInt64} AND {r2:UInt64}
      AND ((SELECT count() FROM prune_log FINAL
            WHERE what IN ('months', 'provenance', 'keep') AND at >= day_from AND at < cut) > 0
           OR canonical IN (SELECT canonical FROM sessions
                            WHERE method IN ('req', 'neg') AND status != 'open' AND ended >= day_from AND ended < cut))),
  -- the written window of each session, with status '' and its skipped kinds, and the asked window of each one that
  -- covered less, with its status
  pieces AS (
    SELECT r, access, method, p.1 AS st, p.2 AS skipped, p.3 AS a, p.4 AS b, p.5 AS full
    FROM (
      SELECT r, access, method, arrayJoin(arrayConcat(
               if(t_from < t_to, [('', skipped, t_from, t_to, full)], []),
               if(since < t_from OR t_to < until, [(st, [], since, until, [])], []))) AS p
      FROM read)),
  -- the pieces of one status and the same skipped kinds that overlap or touch are one window
  windows AS (
    SELECT r, access, method, st, skipped, min(a) AS a, max(b) AS b, groupUniqArrayArray(full) AS full
    FROM (
      SELECT *, sum(a > reach) OVER (PARTITION BY r, access, method, st, skipped ORDER BY a, b
                                     ROWS UNBOUNDED PRECEDING) AS window
      FROM (
        SELECT *, max(b) OVER (PARTITION BY r, access, method, st, skipped ORDER BY a, b
                               ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) AS reach
        FROM pieces))
    GROUP BY r, access, method, st, skipped, window),
  -- the removed months as windows
  removed AS (
    SELECT groupArray((
             multiIf(m = 0, 0, m = 1, 2208988800, toUInt64(toUInt16(first)) * 86400),
             multiIf(m = 0, 1577836800, m = 1, 18446744073709551615, toUInt64(toUInt16(addMonths(first, 1))) * 86400)))
    FROM (SELECT DISTINCT arrayJoin(JSONExtract(arg, 'Array(UInt32)')) AS m,
                          makeDate(intDiv(m, 100), m % 100, 1) AS first
          FROM prune_log FINAL WHERE what IN ('months', 'provenance', 'keep'))),
  -- the stretches between two ends of a window or of a removed month that a window holds, each with the skipped kinds
  -- of every such window
  stretches AS (
    SELECT r, access, method,
           groupArrayIf((a, b, skipped), st = '') AS won,
           arraySort(groupArrayIf((a, b, st), st != '')) AS failed,
           arraySort(arrayDistinct(groupArrayArray(full))) AS full,
           arraySort(arrayDistinct(arrayConcat(won.1, won.2, (SELECT * FROM removed).1,
                                               (SELECT * FROM removed).2))) AS ends,
           arrayFilter(s -> notEmpty(s.3) AND NOT arrayExists(m -> m.1 <= s.1 AND s.1 < m.2, (SELECT * FROM removed)),
             arrayMap((x, y) -> (x, y, arrayDistinct(arrayFilter(w -> w.1 <= x AND y <= w.2, won).3)),
                      arrayPopBack(ends), arrayPopFront(ends))) AS held
    FROM windows
    GROUP BY r, access, method),
  -- a kind is skipped in a stretch when each of its windows skipped it
  alike AS (
    SELECT r, access, method, full, failed, held,
           arrayMap(sets -> arraySort(arrayDistinct(
                              arrayConcat(arrayFlatten(sets).1, arrayMap(k -> k + 1, arrayFlatten(sets).2)))),
                    held.3) AS ends,
           arrayMap((sets, e) -> arrayFilter(
                                   k -> arrayAll(one -> arrayExists(run -> run.1 <= k.1 AND k.2 <= run.2, one), sets),
                                   arrayMap((x, y) -> (x, y - 1), arrayPopBack(e), arrayPopFront(e))),
                    held.3, ends) AS parts,
           arrayMap(ks -> arrayMap(g -> (g[1].1, g[-1].2),
                                   arraySplit((k, before) -> k.1 != before.2 + 1, ks,
                                              arrayPopBack(arrayPushFront(ks, ks[1])))), parts) AS runs,
           arrayMap((s, k) -> (s.1, s.2, k), held, runs) AS each,
           -- a stretch that begins where the one before it ends, with the same kinds, is the same span
           arrayMap(g -> (g[1].1, g[-1].2, g[1].3),
                    arraySplit((s, before) -> (before.2, before.3) != (s.1, s.3), each,
                               arrayPopBack(arrayPushFront(each, each[1])))) AS spans
    FROM stretches)
SELECT r, access, method, spans, arrayFilter(x -> arrayExists(s -> s.1 <= x AND x < s.2, spans), full), failed,
       {d2:UInt16}
FROM alike
