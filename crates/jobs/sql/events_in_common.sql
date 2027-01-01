-- How many events two relays both have, or had. Only the pairs of an event with a relay that came or went, each pair once.
INSERT INTO events_in_common (number, month, relay_id, other, events)
SELECT number, month, least(one, another) AS relay_id, greatest(one, another) AS other, sum(sign) AS events
FROM (
  SELECT number, month, side.1 AS sign, side.2 AS moved, arrayConcat(side.2, arrayIntersect(was.relay_id, now.relay_id)) AS all
  FROM changed
  ARRAY JOIN [(-1, arrayExcept(was.relay_id, now.relay_id)), (1, arrayExcept(now.relay_id, was.relay_id))] AS side
  WHERE number = {number:UInt32} AND notEmpty(side.2))
ARRAY JOIN moved AS one, arrayEnumerate(moved) AS i
ARRAY JOIN arraySlice(all, i + 1) AS another
GROUP BY number, month, relay_id, other
