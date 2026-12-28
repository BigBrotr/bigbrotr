-- The winning version of each replaceable and addressable event (docs/spec/statistics.md#current), from day_new with
-- its arrival, so from day_events and day_pairs too, of one slice {a} to {b} of created_at with the ids {i} to {j}: the
-- highest created_at, then the lowest id. A version dated more than 86,400 s after its arrival does not compete. The
-- table takes the higher of two winners of one key, and adds up the versions: the rows of a day go in place once
-- (docs/spec/statistics.md#sum-once). A version of a removed month can be the winner, the newest one that the removal
-- left (docs/spec/data.md#present-state), and is never counted a second time.
INSERT INTO current_slice
SELECT kind, pubkey, d, max((created_at, bitNot(id))), countIf(readded = 0)
FROM day_new
WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
  AND (kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999)
  AND created_at <= toUInt64(toUnixTimestamp(arrival)) + 86400
GROUP BY kind, pubkey, d
