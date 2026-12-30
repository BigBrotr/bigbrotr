-- Where a part of a coverage table {tbl} is cut when it does not fit, the canonical relays {lo} to {hi} on the insert days {d1}
-- to {d2}: the relay in the middle of those with a row, in place or made by this run ({next}), or a history session of these
-- days, and the last one. And the first and the last of these days with such a session, 0 with none
-- (docs/spec/statistics.md#left-out).
SELECT quantileExactLow(0.5)(r), max(r), minIf(first, first > 0), max(last)
FROM (
  SELECT r, minIf(ins, ins > 0) AS first, max(ins) AS last
  FROM (
    SELECT dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r, ins FROM sessions
    WHERE ins BETWEEN {d1:UInt16} AND {d2:UInt16} AND method IN ('req', 'neg') AND status != 'open'
    UNION ALL
    SELECT relay, 0 FROM {tbl:Identifier}
    UNION ALL
    SELECT relay, 0 FROM {next:Identifier})
  WHERE r BETWEEN {lo:UInt32} AND {hi:UInt32}
  GROUP BY r)
