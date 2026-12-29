-- The seconds per health and the census times of each address on the day {d1} = [s0, s1), which is {d2} too
-- (docs/spec/statistics.md#relay-reach): one row per address with a state at the end of the day, or a check of it. A row
-- of relay_state_log holds from the next whole second to the next row of the address, and only a second inside the slice
-- of a round with status ok is judged, and only a check of such a round counts. The last round that started before s1
-- has finished; no row of a later one is read, so the step gives the same rows whenever it runs.
INSERT INTO relay_reach_next (relay, day, reachable_s, unreachable_s, unknown_s, refused_s, checks, open_ms, read_ms)
WITH
  toInt64({d1:UInt16}) * 86400 AS s0, toInt64({d2:UInt16}) * 86400 + 86400 AS s1,
  toDateTime64(s0, 3, 'UTC') AS t0, toDateTime64(s1, 3, 'UTC') AS t1,
  (SELECT max(round) FROM rounds WHERE started < t1) AS R,
  -- each round from the end of those before it: after the clock was set back two rounds hold the same seconds
  (SELECT groupArray((greatest(a, reach), z))
   FROM (SELECT intDiv(toUnixTimestamp64Milli(started) + 999, 1000) AS a,
                intDiv(toUnixTimestamp64Milli(finished) + 999, 1000) AS z,
                max(z) OVER (ORDER BY a, z ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) AS reach
         FROM rounds WHERE round <= R AND status = 'ok' AND finished > t0 AND started < t1)
   WHERE z > reach) AS slices,
  held AS (   -- the last row of each second, and the last one before the day
    SELECT relay, greatest(intDiv(toUnixTimestamp64Milli(at) + 999, 1000), s0) AS a,
           argMax((health, round_outcome), at) AS h
    FROM relay_state_log
    WHERE at < t1 AND round <= R
    GROUP BY relay, a
    HAVING a < s1),
  spans AS (
    SELECT relay, h.1 AS health, h.2 AS outcome, a,
           leadInFrame(a, 1, s1) OVER (PARTITION BY relay ORDER BY a ROWS BETWEEN CURRENT ROW AND 1 FOLLOWING) AS z,
           toUInt32(arraySum(s -> greatest(0, least(z, s.2) - greatest(a, s.1)), slices)) AS judged
    FROM held)
SELECT relay, toDate({d1:UInt16}) AS day, sum(up) AS reachable, sum(down) AS unreachable,
       86400 - reachable - unreachable - refused, sum(no) AS refused, sum(n),
       arraySort(groupArrayArray(opens)), arraySort(groupArrayArray(reads))
FROM (
  SELECT relay, sumIf(judged, health = 'up' AND outcome NOT IN ('refused', 'unknown')) AS up,
         sumIf(judged, health = 'down' AND outcome NOT IN ('refused', 'unknown')) AS down,
         sumIf(judged, outcome = 'refused') AS no,
         toUInt64(0) AS n, CAST([], 'Array(UInt32)') AS opens, CAST([], 'Array(UInt32)') AS reads
  FROM spans GROUP BY relay
  UNION ALL
  SELECT relay, 0, 0, 0, countIf(type = 'open' AND status IN ('ok', 'fail')),
         groupArrayIf(assumeNotNull(ms), type = 'open' AND status = 'ok' AND ms IS NOT NULL),
         groupArrayIf(assumeNotNull(ms), type = 'read' AND status = 'ok' AND ms IS NOT NULL)
  FROM (   -- a row can be there twice (docs/spec/data.md#insert-token)
    SELECT DISTINCT relay, type, at, status, ms FROM checks
    WHERE type IN ('open', 'read') AND method < 128 AND at >= t0 AND at < t1
      AND round IN (SELECT round FROM rounds WHERE round <= R AND status = 'ok'))
  GROUP BY relay)
GROUP BY relay
