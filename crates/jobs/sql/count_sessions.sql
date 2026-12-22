-- The closed req and neg sessions of the canonical relays {r1} to {r2} that ended up to the insert day {d2}, per cell
-- of {width} relays, each cell named by its first relay (docs/spec/statistics.md#coverage). Rows, not distinct sessions: a
-- slice bounds what a statement reads.
SELECT intDiv(dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS canonical, {width:UInt64})
         * {width:UInt64} AS cell,
       count() AS n
FROM sessions
WHERE method IN ('req', 'neg') AND status != 'open' AND ended < toDateTime64(toDate({d2:UInt16}) + 1, 3, 'UTC')
  AND canonical BETWEEN {r1:UInt64} AND {r2:UInt64}
GROUP BY cell
