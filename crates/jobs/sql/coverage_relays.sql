-- Where the canonical relays {lo} to {hi} are cut in two when the coverage of the insert days {d1} to {d2} does not fit: the
-- one in the middle of those with a row or a history session of these days, and the last one
-- (docs/spec/statistics.md#coverage).
SELECT quantileExactLow(0.5)(r), max(r)
FROM (
  SELECT dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r FROM sessions
  WHERE ins BETWEEN {d1:UInt16} AND {d2:UInt16} AND method IN ('req', 'neg') AND status != 'open'
  UNION DISTINCT
  SELECT relay FROM coverage_span)
WHERE r BETWEEN {lo:UInt32} AND {hi:UInt32}
