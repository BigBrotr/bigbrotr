-- The authors of each day of created_at (docs/spec/statistics.md#author-day), from day_new, of one
-- slice {a} to {b} of created_at with the ids {i} to {j}. An event signed with a one-time key makes no author active.
INSERT INTO author_day_slice
SELECT toDate(toDateTime(least(created_at, 4294967295))) AS day, toFixedString(substring(pubkey, 1, 8), 8) AS pk8
FROM day_new
WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
  AND readded = 0 AND kind NOT IN one_time_kinds
GROUP BY day, pk8
