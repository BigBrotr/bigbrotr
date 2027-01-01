-- How long from the time in an event to the first relay that gave it live, to the second and to the fifth. Not of one_time_kinds: by
-- its NIP a gift wrap has a false time.
INSERT INTO delay_day (number, month, day, kind, nth, at_most, events)
SELECT number, month, day, kind, l.nth AS nth, l.at_most AS at_most, sum(l.sign) AS events
FROM changed ARRAY JOIN live AS l
WHERE number = {number:UInt32} AND kind NOT IN (SELECT kind FROM one_time_kinds)
GROUP BY number, month, day, kind, nth, at_most
