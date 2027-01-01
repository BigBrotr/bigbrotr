-- The sets of the relays that are online at {until} and have an event of the last full month, each with its events (sampled.sql). Not has() with the array of
-- all relays: inside arrayFilter the engine copies that array for each row (12 M events: 91 s; with IN, 24 M: 2 s).
SELECT arrayFilter(r -> r IN (
         SELECT relay_url_id FROM relay_checks WHERE at BETWEEN toDateTime({until:UInt64}) - INTERVAL 3 DAY AND toDateTime({until:UInt64})
         GROUP BY relay_url_id HAVING (argMax((state, until), at) AS newest).1 = 'online' AND newest.2 >= toDateTime({until:UInt64})), relays) AS online,
       count() AS events
FROM sampled
WHERE number = {number:UInt32} AND month = toYYYYMM(toStartOfMonth(toDate({day:UInt16}) + 1) - 1)
GROUP BY online HAVING notEmpty(online)
