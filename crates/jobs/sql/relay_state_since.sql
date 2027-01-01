-- From when the rows of a relay are evidence of it, for a replay of the rounds from {from} up to {to}, both in ms: its
-- last change of state before {from}, and in the range each change of state that no round made (an operator, a
-- validation, a test for an alias). `validated`: the relay was `active` or an alias before, or is now.
SELECT relay_url_id, toUnixTimestamp64Milli(at) AS at_ms, toString(to_state) AS state, round != 0 AS by_round, validated
FROM (
  SELECT relay_url_id, at, to_state, round,
         max(from_state IN ('active', 'alias') OR to_state IN ('active', 'alias')) OVER past AS validated,
         maxIf(at, at < fromUnixTimestamp64Milli({from:Int64})) OVER (PARTITION BY relay_url_id) AS before
  FROM relay_state_log
  WHERE from_state != to_state AND at < fromUnixTimestamp64Milli({to:Int64})
  WINDOW past AS (PARTITION BY relay_url_id ORDER BY at ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW))
WHERE at = before OR (round = 0 AND at >= fromUnixTimestamp64Milli({from:Int64}))
ORDER BY relay_url_id, at
