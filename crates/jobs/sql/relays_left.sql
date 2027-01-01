-- The events of the last full month (sampled.sql) that are on none of the relays {had}, each with its relays that are online at {until}.
-- The round 0 takes them from the sample, each later one from the round before. Not has() with the array of all relays: inside
-- arrayFilter the engine copies that array for each row (12 M events: 91 s; with IN, 24 M: 2 s).
INSERT INTO relays_left (number, round, relays)
SELECT {number:UInt32}, {round:UInt32}, relays
FROM (
  SELECT arrayFilter(r -> r IN (
           SELECT relay_url_id FROM relay_checks WHERE at BETWEEN toDateTime({until:UInt64}) - INTERVAL 3 DAY AND toDateTime({until:UInt64})
           GROUP BY relay_url_id HAVING (argMax((state, until), at) AS newest).1 = 'online' AND newest.2 >= toDateTime({until:UInt64})), relays) AS relays
  FROM sampled
  WHERE {round:UInt32} = 0 AND number = {number:UInt32} AND month = toYYYYMM(toStartOfMonth(toDate({day:UInt16}) + 1) - 1)
  UNION ALL
  SELECT relays FROM relays_left WHERE number = {number:UInt32} AND round + 1 = {round:UInt32})
WHERE notEmpty(relays) AND NOT hasAny(relays, {had:Array(UInt32)})
