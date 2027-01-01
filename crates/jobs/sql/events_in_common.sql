-- How many events two relays both have, or had. Each relay as the set of its events, so an event on a thousand relays costs
-- a thousand steps and not half a million pairs.
INSERT INTO events_in_common (number, month, relay_id, other, events)
WITH relays AS (
  SELECT month, x.2 AS relay_id, groupBitmapStateIf(event, x.1) AS after, groupBitmapStateIf(event, NOT x.1) AS before
  FROM changed ARRAY JOIN arrayConcat(arrayMap(r -> (false, r.relay_id), was), arrayMap(r -> (true, r.relay_id), now)) AS x
  WHERE number = {number:UInt32} AND was.relay_id != now.relay_id
  GROUP BY month, relay_id)
SELECT {number:UInt32}, one.month, one.relay_id, another.relay_id,
       toInt64(bitmapAndCardinality(one.after, another.after)) - toInt64(bitmapAndCardinality(one.before, another.before)) AS events
FROM relays AS one INNER JOIN relays AS another ON one.month = another.month AND one.relay_id < another.relay_id
WHERE events != 0
