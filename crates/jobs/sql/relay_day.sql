-- How many events of each day a relay has: ever, and still now. The oldest day that it still has says how far down it goes, but for the kinds of which only the newest version counts.
INSERT INTO relay_day (number, relay_id, month, day, versioned, events, held)
SELECT number, m.relay_id AS relay_id, month, day, kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999 AS versioned,
       sum(m.sign) AS events, sum(m.sign * m.held) AS held
FROM changed ARRAY JOIN moves AS m
WHERE number = {number:UInt32}
GROUP BY number, relay_id, month, day, versioned
