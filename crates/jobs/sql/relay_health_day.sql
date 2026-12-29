-- What the UTC day {d} says of each relay, without the outcomes of its rounds, which `core::relay_state` gives
-- (docs/spec/data.md#census-derived): the counts and the medians of nearest rank of the census checks, and the state, the
-- health and the NIP-11 document at the end of the day. No row of a round stored `unknown` counts, and one that is there
-- twice counts once (docs/spec/data.md#insert-token). What the day does not
-- change stands in the row of the day before; {first}: the table has no such day, and the rows of all time are read.
WITH toDateTime64(86400 * toUInt32({d:UInt16}), 3, 'UTC') AS t0, t0 + INTERVAL 1 DAY AS t1,
  if({first:Bool}, toDateTime64(0, 3, 'UTC'), t0) AS since,
  before AS (
    SELECT relay, state, health, doc, doc_norm FROM relay_health_day FINAL
    WHERE NOT {first:Bool} AND day = toDate({d:UInt16} - 1))
SELECT relay, {d:UInt16} AS day, open_ok, read_ok, write_ok, open_p50_ms, read_p50_ms, toString(s.state) AS state,
       toString(s.health) AS health, lower(hex(d.docs.1)) AS doc, lower(hex(d.docs.2)) AS doc_norm
FROM (
  SELECT relay, toUInt16(countIf(type = 'open' AND status = 'ok')) AS open_ok,
         toUInt16(countIf(type = 'read' AND status = 'ok')) AS read_ok,
         toUInt16(countIf(type = 'write' AND status = 'ok')) AS write_ok,
         if(countIf(type = 'open' AND status = 'ok' AND ms IS NOT NULL) = 0, NULL,
            quantileExactLowIf(0.5)(assumeNotNull(ms), type = 'open' AND status = 'ok' AND ms IS NOT NULL)) AS open_p50_ms,
         if(countIf(type = 'read' AND status = 'ok' AND ms IS NOT NULL) = 0, NULL,
            quantileExactLowIf(0.5)(assumeNotNull(ms), type = 'read' AND status = 'ok' AND ms IS NOT NULL)) AS read_p50_ms
  FROM (
    SELECT DISTINCT relay, type, at, status, ms FROM checks
    WHERE method < 128 AND relay != 0 AND at >= t0 AND at < t1
      AND round NOT IN (SELECT round FROM rounds WHERE status = 'unknown' AND started < t1 AND finished > t0))
  GROUP BY relay) AS c
FULL JOIN (
  SELECT relay, argMax(to_state, at) AS state, argMax(health, at) AS health
  FROM (
    SELECT relay, at, to_state, health FROM relay_state_log WHERE at >= since AND at < t1
    UNION ALL
    SELECT relay, t0 - INTERVAL 1 MILLISECOND, state, health FROM before WHERE state != '')
  GROUP BY relay) AS s USING (relay)
FULL JOIN (
  SELECT relay, argMax((doc, doc_norm), at) AS docs
  FROM (
    SELECT relay, at, doc, doc_norm FROM checks
    WHERE type = 'nip11' AND method < 128 AND doc IS NOT NULL AND at >= since AND at < t1
      AND round NOT IN (SELECT round FROM rounds WHERE status = 'unknown' AND started < t1 AND finished > since)
    UNION ALL
    SELECT relay, t0 - INTERVAL 1 MILLISECOND, doc, doc_norm FROM before WHERE doc IS NOT NULL)
  GROUP BY relay) AS d USING (relay)
ORDER BY relay
