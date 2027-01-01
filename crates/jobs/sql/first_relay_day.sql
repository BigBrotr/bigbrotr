-- Which relay gave an event first, of the events of delay_day, and how long after the time in it.
INSERT INTO first_relay_day (number, month, day, relay_id, at_most, events)
SELECT number, month, day, l.relay_id AS relay_id, l.at_most AS at_most, sum(l.sign) AS events
FROM changed ARRAY JOIN live AS l
WHERE number = {number:UInt32} AND l.nth = 1 AND kind NOT IN (SELECT kind FROM one_time_kinds)
GROUP BY number, month, day, relay_id, at_most
