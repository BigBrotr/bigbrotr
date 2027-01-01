-- On how many relays is an event: ever, and still now (0: on none any more).
INSERT INTO copies_per_event (number, month, kind, by, relays, events)
SELECT number, month, kind, x.1 AS by, x.2 AS relays, sum(x.3) AS events
FROM changed
ARRAY JOIN arrayConcat(if(empty(was), [], [('ever', length(was), -1), ('now', countEqual(was.held, 1), -1)]),
                       if(empty(now), [], [('ever', length(now), 1), ('now', countEqual(now.held, 1), 1)])) AS x
WHERE number = {number:UInt32}
GROUP BY number, month, kind, by, relays
