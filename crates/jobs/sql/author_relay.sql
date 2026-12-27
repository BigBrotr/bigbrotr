-- The new pairs of each author and relay per insert day (docs/spec/statistics.md#author-relay), from day_pairs, of
-- one slice {a} to {b} of created_at with the ids {i} to {j}. The kinds of one-time keys are left out, so every key is
-- an author, and so is a pair whose event has no body row. The restricted kinds have rows of their own.
INSERT INTO author_relay_slice
SELECT toFixedString(substring(pubkey, 1, 8), 8) AS pk8, relay, mi, has({restricted:Array(UInt16)}, kind) AS of_party, count()
FROM day_pairs
WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
  AND mi BETWEEN {d1:UInt16} AND {d2:UInt16} AND readded = 0 AND kind NOT IN one_time_kinds AND pubkey != toFixedString('', 32)
GROUP BY pk8, relay, mi, of_party
