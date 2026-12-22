-- The denominators of the created_at month {M} (YYYYMM) for the kind {K}, or with {any} for a count with no kind, at
-- the end of the insert day {T} (docs/spec/statistics.md#coverage). {since}: the oldest created_at that history asks
-- for at the cut. {cfg_skipped}: the kinds that it does not ask for, as runs (first, last).
WITH
  makeDate(intDiv({M:UInt32}, 100), {M:UInt32} % 100, 1) AS m_day,
  addMonths(m_day, 1) AS m_next,
  toUInt64(toUInt16(m_day)) * 86400 AS m_from,
  toUInt64(toUInt16(m_next)) * 86400 AS m_to,
  toDateTime64(toDate({T:UInt16}) + 1, 3, 'UTC') AS cut,
  greatest(m_from, {since:UInt64}) AS w_from,
  least(m_to, toUInt64(toUnixTimestamp(cut))) AS w_to,
  if(w_from < w_to, w_to - w_from, 0) AS window_s,
  dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS canonical,
  -- an earlier cut than the one of the table is computed from the sessions, and so is any cut while the table is empty
  (SELECT max(as_of) FROM coverage_month) BETWEEN 1 AND {T:UInt16} AS stored,
  -- a session started, or collect tried the relay, from the start of the month to the cut
  collected AS (
    SELECT DISTINCT r FROM (
      SELECT canonical AS r FROM sessions
      WHERE started >= toDateTime64(m_day, 3, 'UTC') AND started < cut
      UNION ALL
      SELECT canonical AS r FROM checks
      WHERE method = 128 AND relay != 0 AND at >= toDateTime64(m_day, 3, 'UTC') AND at < cut)),
  cov AS (
    SELECT relay AS r, covered_s, kinds_skipped FROM coverage_month FINAL WHERE stored AND month = {M:UInt32}
    UNION ALL
    SELECT r, sum(greatest(0, toInt64(b) - toInt64(greatest(a, reach)))), groupUniqArrayArrayIf(skipped, a < b)
    FROM (
      SELECT canonical AS r, access, method, greatest(t_from, m_from) AS a, least(t_to, m_to) AS b,
             JSONExtract(filter, 'kept', 'Array(Tuple(UInt16, UInt16))') AS kept,
             if(JSONHas(filter, 'kept'),
                arrayFilter(k -> k.1 <= k.2, arrayZip(arrayPushFront(arrayMap(k -> k.2 + 1, kept), 0),
                                                      arrayPushBack(arrayMap(k -> k.1 - 1, kept), 65535))),
                JSONExtract(filter, 'skipped', 'Array(Tuple(UInt16, UInt16))')) AS skipped,
             max(b) OVER (PARTITION BY r, access, method ORDER BY a, b
                          ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) AS reach
      FROM sessions FINAL
      WHERE NOT stored AND method IN ('req', 'neg') AND status != 'open' AND ended < cut
        AND t_from < m_to AND t_to > m_from)
    GROUP BY r, access, method),
  covered AS (
    SELECT DISTINCT r FROM cov
    WHERE window_s > 0 AND covered_s >= 0.9 * window_s
      AND if({any:Bool},
             arrayAll(k -> arrayExists(c -> c.1 <= k.1 AND k.2 <= c.2, {cfg_skipped:Array(Tuple(UInt16, UInt16))}),
                      kinds_skipped),
             NOT arrayExists(k -> {K:UInt16} BETWEEN k.1 AND k.2, kinds_skipped))
      -- the relay had an event of the month or an older one
      AND r IN (SELECT relay FROM relay_day FINAL WHERE ins <= {T:UInt16} AND day < m_next AND n > 0)
      -- no horizon that an audit found meets the month
      AND r NOT IN (SELECT canonical FROM retention
                    WHERE at < cut AND t_from < t_min AND t_from < m_to AND t_min > m_from)),
  weight AS (
    SELECT relay AS r, sum(n) AS w FROM relay_day FINAL
    WHERE ins <= {T:UInt16} AND day >= addMonths(m_day, -3) AND day < m_day
    GROUP BY r)
SELECT toUInt64(count()) AS relays_collected,
       toUInt64(countIf(r IN covered)) AS relays_covered,
       sumIf(w, r IN covered) / nullIf(sum(w), 0) AS weighted_share,
       ifNull(relays_covered / nullIf(relays_collected, 0) < 0.8, 1) OR ifNull(weighted_share < 0.8, 0) AS low_coverage
FROM collected LEFT JOIN weight USING (r)
HAVING window_s > 0
