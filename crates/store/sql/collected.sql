-- The canonical relays that collect read from the start of the month {first} (YYYYMM) to the end of the insert day {T}
-- (docs/spec/statistics.md#coverage), under the last month in which it did: a session that started, or a connection that
-- collect tried. The row that a restore writes for a lost month is no read, and neither is a session that asked no kind.
-- The live rows of collect are the most of `checks` and tell nothing more: a live session is renewed each day. The relays
-- of a month are a bitmap in hex, as they go on in a parameter, which ClickHouse ends at 128 KiB: 4 bytes for each relay
-- at most, and fewer when their numbers are close.
WITH
  toDateTime64(makeDate(intDiv({first:UInt32}, 100), {first:UInt32} % 100, 1), 3, 'UTC') AS start,
  toDateTime64(toDate({T:UInt16}) + 1, 3, 'UTC') AS cut
SELECT month, hex(groupBitmapState(relay)) AS relays
FROM (
  SELECT dictGetOrDefault('canon', 'canonical', toUInt64(address), address) AS relay, toYYYYMM(max(last), 'UTC') AS month
  FROM (
    SELECT relay AS address, max(started) AS last FROM sessions
    WHERE started >= start AND started < cut AND NOT JSONExtractBool(filter, 'lost')
      AND NOT (method != 'live' AND JSONExtractRaw(filter, 'kept') = '[]') GROUP BY relay
    UNION ALL
    SELECT relay AS address, max(at) AS last FROM checks
    WHERE type IN ('open', 'read') AND method = 128 AND relay != 0 AND at >= start AND at < cut GROUP BY relay)
  GROUP BY relay)
GROUP BY month
