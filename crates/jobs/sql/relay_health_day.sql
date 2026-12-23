-- What the UTC day {d} says of each relay, without the outcomes of its rounds, which `core::relay_state` gives
-- (docs/spec/data.md#census-derived): the counts and the medians of nearest rank of the census checks, and the state, the
-- health and the NIP-11 document at the end of the day. No row of a round stored `unknown` counts.
WITH toDateTime64(86400 * toUInt32({d:UInt16}), 3, 'UTC') AS t0, t0 + INTERVAL 1 DAY AS t1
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
  FROM checks
  WHERE method < 128 AND relay != 0 AND at >= t0 AND at < t1
    AND round NOT IN (SELECT round FROM rounds WHERE status = 'unknown' AND started < t1 AND finished > t0)
  GROUP BY relay) AS c
FULL JOIN (
  SELECT relay, argMax(to_state, at) AS state, argMax(health, at) AS health
  FROM relay_state_log WHERE at < t1 GROUP BY relay) AS s USING (relay)
LEFT JOIN (
  SELECT relay, argMax((doc, doc_norm), at) AS docs
  FROM checks
  WHERE type = 'nip11' AND method < 128 AND doc IS NOT NULL AND at < t1
    AND round NOT IN (SELECT round FROM rounds WHERE status = 'unknown' AND started < t1)
  GROUP BY relay) AS d USING (relay)
ORDER BY relay
