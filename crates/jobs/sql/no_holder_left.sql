-- The events of the month {m} per kind, by what the audits found of their copies on every relay that held them
-- (docs/spec/statistics.md#no-holder-left). No audit marks an event of a restricted kind gone, so these are left out.
INSERT INTO no_holder_left_next
SELECT {m:UInt32}, kind, count(), countIf(unaudited AND NOT caused), countIf(caused), countIf(lost AND NOT unaudited),
       {d:UInt16}
FROM (
  SELECT kind, arrayExists(c -> c NOT IN ('', 'unexplained'), copies.removed) AS caused,
         has(copies.audited, 0) AS unaudited, NOT arrayExists(c -> c != 'unexplained', copies.removed) AS lost
  FROM month_events
  WHERE NOT restricted)
GROUP BY kind
