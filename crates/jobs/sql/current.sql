-- The winning version of each replaceable and addressable event (docs/spec/statistics.md#current), from day_new with
-- its arrival, so from day_events and day_pairs too: the highest created_at, then the lowest id. A version dated more
-- than 86,400 s after its arrival does not compete. versions is a sum: the rows of a day go in place once
-- (docs/spec/statistics.md#sum-once).
INSERT INTO current_next
SELECT kind, pubkey, if(kind >= 30000, arrayFirst(t -> t[1] = 'd', tags)[2], '') AS dt,
       max((created_at, bitNot(id))), count()
FROM day_new
WHERE (kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999)
  AND created_at <= toUInt64(toUnixTimestamp(arrival)) + 86400
  AND readded = 0
GROUP BY kind, pubkey, dt
