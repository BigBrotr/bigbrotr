-- The denominators of counts of the created_at months {of}, each (month YYYYMM, true for a count with no kind, kind), at
-- the end of the insert day {T} (docs/spec/statistics.md#coverage): one row for each. {since}: the oldest created_at
-- that history asks for at the cut, before the end of each of the months; each of them has begun at the cut.
-- {cfg_skipped}: the kinds that history does not ask for, as runs (first, last). {read}: the rows of collected.sql from
-- the first month on, a statement of its own, so that the rows of `checks` and those of `relay_day` do not add up to
-- one limit. {weighed}: those of the months whose weighted_share is asked for; it is NULL for the others.
WITH
  toDateTime64(toDate({T:UInt16}) + 1, 3, 'UTC') AS cut,
  dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS canonical,
  -- an earlier cut than the one of the table is computed from the sessions, and so is any cut while the table is empty
  (SELECT max(as_of) FROM coverage_month) BETWEEN 1 AND {T:UInt16} AS stored,
  -- of each month: its number, its first day, its first second and the one after it, its seconds that history asks for
  -- up to the cut
  (SELECT groupArray((m, day, m_from, m_to, least(m_to, toUInt64(toUnixTimestamp(cut))) - greatest(m_from, {since:UInt64})))
   FROM (SELECT DISTINCT x.1 AS m, makeDate(intDiv(m, 100), m % 100, 1) AS day, toUInt64(toUInt16(day)) * 86400 AS m_from,
                toUInt64(toUInt16(addMonths(day, 1))) * 86400 AS m_to
         FROM (SELECT arrayJoin({of:Array(Tuple(UInt32, Bool, UInt16))}) AS x))) AS months,
  addMonths(arrayMax(x -> x.2, months), 1) AS last_day,
  -- the days of relay_day that have the weights: those of the 3 months before each month
  arrayFilter(x -> has({weighed:Array(UInt32)}, x.1), months) AS weights,
  addMonths(arrayMin(x -> x.2, weights), -3) AS weights_from,
  arrayMax(x -> x.2, weights) AS weights_to,
  -- whether relay_span ends at the cut: relay_day gets the next day before it, so with both at the cut none of its rows is
  -- of that day
  (SELECT count() FROM derived_state FINAL
   WHERE tbl IN ('relay_day', 'relay_span') AND done_ins = {T:UInt16}) = 2 AS is_at_cut,
  -- a build of relay_span after a removal of months does not find their events
  (SELECT count() FROM prune_log WHERE what IN ('months', 'keep', 'provenance')) = 0 AS is_span_whole,
  read AS (SELECT arrayJoin(bitmapToArray(CAST(unhex(x.2) AS AggregateFunction(groupBitmap, UInt32)))) AS r, x.1 AS last
           FROM (SELECT arrayJoin({read:Array(Tuple(UInt32, String))}) AS x)),
  cov AS (
    SELECT month AS m, relay AS r, covered_s, kinds_skipped FROM coverage_month FINAL
    WHERE stored AND month IN (SELECT arrayJoin(months).1)
    UNION ALL
    SELECT m, r, sum(greatest(0, toInt64(b) - toInt64(greatest(a, reach)))), groupUniqArrayArrayIf(skipped, a < b)
    FROM (
      SELECT canonical AS r, access, method, x.1 AS m, greatest(t_from, x.3) AS a, least(t_to, x.4) AS b,
             JSONExtract(filter, 'kept', 'Array(Tuple(UInt16, UInt16))') AS kept,
             if(JSONHas(filter, 'kept'),
                arrayFilter(k -> k.1 <= k.2, arrayZip(arrayPushFront(arrayMap(k -> k.2 + 1, kept), 0),
                                                      arrayPushBack(arrayMap(k -> k.1 - 1, kept), 65535))),
                JSONExtract(filter, 'skipped', 'Array(Tuple(UInt16, UInt16))')) AS skipped,
             max(b) OVER (PARTITION BY r, access, method, m ORDER BY a, b
                          ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) AS reach
      FROM (SELECT relay, access, method, t_from, t_to, filter,
                   arrayJoin(arrayFilter(x -> t_from < x.4 AND t_to > x.3, months)) AS x
            FROM sessions FINAL
            WHERE NOT stored AND method IN ('req', 'neg') AND status != 'open' AND ins <= {T:UInt16}))
    GROUP BY r, access, method, m),
  -- the oldest event of each relay, with its day in relay_day
  oldest AS (
    SELECT relay AS r, min(first_ca) AS ca, toDate(toUInt16(least(intDiv(ca, 86400), 49709))) AS day
    FROM relay_span GROUP BY relay),
  -- the relays whose oldest event the cut has: at a cut before the end of relay_span the row of its day says so
  known AS (
    SELECT r, toStartOfMonth(day) AS first FROM oldest
    WHERE (is_span_whole OR ca < arrayMin(x -> x.4, months))
      AND (is_at_cut OR (r, day) IN (SELECT relay, day FROM relay_day
                                     WHERE (relay, day) IN (SELECT r, day FROM oldest) AND ins <= {T:UInt16} AND n > 0))),
  -- of each relay with an event before the end of the last month: the month of the oldest one, and the events of the 3
  -- months before each month. relay_day grows with the age of the record, so only these months are read from it, and all
  -- days of the relays that are not known: few, for the oldest event of a relay seldom comes after its first weeks
  held AS (
    SELECT relay AS r, 1 AS is_there, min(day) AS first,
           sumMap(map(addMonths(day, 1), n, addMonths(day, 2), n, addMonths(day, 3), n)) AS before
    FROM (SELECT relay, toStartOfMonth(day) AS day, sum(n) AS n FROM relay_day FINAL
          WHERE ins <= {T:UInt16} AND day < last_day
            AND (notEmpty(weights) AND day >= weights_from AND day < weights_to
                 OR relay IN (SELECT r FROM read WHERE r NOT IN (SELECT r FROM known)))
          GROUP BY relay, day HAVING n > 0
          UNION ALL
          SELECT r, first, 0 FROM known)
    GROUP BY relay),
  -- the horizons that the audits found: a relay whose horizons take over 10% of a month did not give it. One event that
  -- the relay deleted at the start of a month makes a horizon too, of a few seconds. Those of one kind alone say it of
  -- that kind
  gone AS (
    SELECT canonical AS r, groupArrayIf((t_from, t_min), kind IS NULL) AS horizons,
           groupArrayIf((t_from, t_min, assumeNotNull(kind)), kind IS NOT NULL) AS of_kinds
    FROM retention WHERE at < cut AND t_from < t_min GROUP BY r),
  -- of each month the relays with the same skipped kinds, one list for each access and method that covered it, with the
  -- kinds that the relay did not keep; none for a relay that covered it with no session or could not hold events of it
  relays AS (
    SELECT c.x.1 AS m, covering, count() AS n, sum(h.before[c.x.2]) AS w
    FROM (SELECT r, arrayJoin(arrayFilter(x -> last >= x.1, months)) AS x FROM read) AS c
    LEFT JOIN held AS h ON h.r = c.r
    LEFT JOIN gone AS g ON g.r = c.r
    LEFT JOIN (SELECT m, r, groupArray((kinds_skipped, covered_s)) AS found FROM cov GROUP BY m, r) AS v
           ON v.m = c.x.1 AND v.r = c.r
    GROUP BY m, if(h.is_there AND h.first <= c.x.2
                     AND arrayReduce('intervalLengthSum',
                                     arrayMap(t -> greatest(t.1, c.x.3, {since:UInt64}),
                                              arrayFilter(t -> t.1 < c.x.4 AND t.2 > greatest(c.x.3, {since:UInt64}),
                                                          g.horizons) AS of_month),
                                     arrayMap(t -> least(t.2, c.x.4), of_month)) <= 0.1 * c.x.5,
                   arrayMap(f -> arrayConcat(f.1, arrayMap(k -> (k, k), arrayFilter(
                              of -> arrayReduce('intervalLengthSum',
                                                arrayMap(t -> greatest(t.1, c.x.3, {since:UInt64}),
                                                         arrayFilter(t -> t.3 = of AND t.1 < c.x.4 AND t.2 > greatest(c.x.3, {since:UInt64}),
                                                                     g.of_kinds)),
                                                arrayMap(t -> least(t.2, c.x.4),
                                                         arrayFilter(t -> t.3 = of AND t.1 < c.x.4 AND t.2 > greatest(c.x.3, {since:UInt64}),
                                                                     g.of_kinds))) > 0.1 * c.x.5,
                              arrayDistinct(g.of_kinds.3)))),
                            arrayFilter(f -> f.2 >= 0.9 * c.x.5, v.found)), []) AS covering)
SELECT a.x.1 AS month, a.x.2 AS any_kind, a.x.3 AS kind,
       toUInt64(sum(l.n)) AS relays_collected,
       toUInt64(sumIf(l.n, arrayExists(
         s -> if(a.x.2,
                 arrayAll(k -> arrayExists(c -> c.1 <= k.1 AND k.2 <= c.2, {cfg_skipped:Array(Tuple(UInt16, UInt16))}), s),
                 NOT arrayExists(k -> a.x.3 BETWEEN k.1 AND k.2, s)), l.covering)
         -- no relay gives a party's events to everybody (docs/spec/data.md#silence)
         AND (a.x.2 OR a.x.3 NOT IN (SELECT kind FROM kinds WHERE has(marks, 'restricted'))) AS is_covered)) AS relays_covered,
       if(has({weighed:Array(UInt32)}, month), sumIf(l.w, is_covered) / nullIf(sum(l.w), 0), NULL) AS weighted_share,
       ifNull(relays_covered / nullIf(relays_collected, 0) < 0.8, 1) OR ifNull(weighted_share < 0.8, 0) AS low_coverage
FROM (SELECT arrayJoin(arrayDistinct({of:Array(Tuple(UInt32, Bool, UInt16))})) AS x) AS a
LEFT JOIN relays AS l ON l.m = a.x.1
GROUP BY month, any_kind, kind
