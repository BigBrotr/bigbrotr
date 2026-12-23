-- The events of each canonical relay in one slice {a} to {b} of the month {m}: the monthly table of the runner's tests.
INSERT INTO relay_month_slice
SELECT dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r, {m:UInt32}, uniqExact(id), {d:UInt16}
FROM sightings
WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
  AND ins <= {d:UInt16}
GROUP BY r
