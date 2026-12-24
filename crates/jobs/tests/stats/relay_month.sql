-- The events of each canonical relay in one slice {a} to {b} of the month {m}: the monthly table of the runner's tests.
INSERT INTO relay_month_slice
SELECT r, {m:UInt32}, uniqExact(id), {d:UInt16}
FROM month_events ARRAY JOIN copies.relay AS r
WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
GROUP BY r
