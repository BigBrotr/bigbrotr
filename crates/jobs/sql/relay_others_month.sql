-- On how many other relays the events of a relay are, or were; 0: no other relay ever had them. One copy more moves the line of
-- every relay that has the event.
INSERT INTO relay_others_month (number, relay_id, month, others, events)
SELECT number, x.1 AS relay_id, month, x.2 AS others, sum(x.3) AS events
FROM changed
ARRAY JOIN arrayConcat(arrayMap(r -> (r.relay_id, length(was) - 1, -1), was), arrayMap(r -> (r.relay_id, length(now) - 1, 1), now)) AS x
WHERE number = {number:UInt32} AND was.relay_id != now.relay_id
GROUP BY number, relay_id, month, others
