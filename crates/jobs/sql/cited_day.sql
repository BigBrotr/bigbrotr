-- The events that the new events of the insert days refer to, from the facet `cited` of day_new, one slice {a} to {b} of
-- created_at with the ids {i} to {j} (docs/spec/statistics.md#cited-day), into cited_day_part: one row for a target and
-- an author, with the kinds of its references as bits: 1 reply, 2 quote, 4 reaction, 8 repost, 16 zap receipt. Two
-- slices can give two rows of a key, and cited_day_sum joins them.
INSERT INTO cited_day_slice
SELECT fi AS ins, toFixedString(substring(f.2, 2), 32) AS target, toFixedString(substring(pubkey, 1, 8), 8) AS pk8,
       groupBitOr(toUInt8(bitShiftLeft(1, position('rq+xz', substring(f.2, 1, 1)) - 1))) AS refs
FROM day_new
ARRAY JOIN facets AS f
WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
  AND readded = 0 AND f.1 = 'cited'
GROUP BY ins, target, pk8
