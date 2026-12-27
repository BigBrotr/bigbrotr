-- The events of each key and kind (docs/spec/statistics.md#author-kind), from day_new, of one slice {a} to
-- {b} of created_at with the ids {i} to {j}. n is a sum: the table adds up the slices, and the rows of a day go in place
-- once (docs/spec/statistics.md#sum-once).
INSERT INTO author_kind_slice
SELECT pubkey, kind, count(), min(created_at), max(created_at), min(fi)
FROM day_new
WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
  AND readded = 0
GROUP BY pubkey, kind
