-- Of the canonical relays that collect read from the start of each month of {MONTHS} (YYYYMM) to the end of the insert
-- day {T}, those that no session gave a second of the month, in the first of the three words that holds
-- (docs/spec/api.md#res-coverage). The relays are those of crates/store/sql/collected.sql.
WITH
  toDateTime64(toDate({T}) + 1, 3, 'UTC') AS cut,
  arrayMap(m -> (m, toDateTime64(makeDate(intDiv(m, 100), m % 100, 1), 3, 'UTC')), {MONTHS}) AS months,
  arrayMin(months.2) AS first,
  collected AS (
    SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(address), address) AS relay, max(last) AS last
    FROM (
      SELECT relay AS address, max(started) AS last FROM bigbrotr.sessions
      WHERE started >= first AND started < cut AND NOT JSONExtractBool(filter, 'lost')
        AND NOT (method != 'live' AND JSONExtractRaw(filter, 'kept') = '[]') GROUP BY relay
      UNION ALL
      SELECT relay AS address, max(at) AS last FROM bigbrotr.checks
      WHERE type IN ('open', 'read') AND method = 128 AND relay != 0 AND at >= first AND at < cut GROUP BY relay)
    GROUP BY relay),
  asked AS (
    SELECT relay, month, max(covered_s) AS covered, groupUniqArrayArray(mapKeys(statuses)) AS ends
    FROM bigbrotr.coverage_month FINAL WHERE month IN {MONTHS} GROUP BY relay, month)
SELECT toUInt32(c.m.1) AS month,
       countIf(hasAny(a.ends, ['refused_auth', 'refused_size', 'refused_age']) AS is_refused) AS refused,
       countIf(NOT is_refused AND has(a.ends, 'refused')) AS paused,
       countIf(NOT is_refused AND NOT has(a.ends, 'refused')) AS not_asked
FROM (SELECT relay, arrayJoin(arrayFilter(x -> last >= x.2, months)) AS m FROM collected) AS c
LEFT JOIN asked AS a ON a.relay = c.relay AND a.month = c.m.1
WHERE a.covered = 0
GROUP BY month
