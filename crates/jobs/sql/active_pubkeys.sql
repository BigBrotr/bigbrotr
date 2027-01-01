-- How many pubkeys signed an event of each day: of one kind, and of any (-1).
INSERT INTO active_pubkeys (number, month, day, kind, pubkeys)
SELECT number, d.1 AS month, d.2 AS day, d.3 AS kind, sum(side.1) AS pubkeys
FROM pubkeys_changed
ARRAY JOIN [(-1, was), (1, now)] AS side
ARRAY JOIN arrayConcat(arrayMap(d -> (d.month, d.day, toInt32(d.kind)), side.2), arrayDistinct(arrayMap(d -> (d.month, d.day, -1), side.2))) AS d
WHERE number = {number:UInt32}
GROUP BY number, month, day, kind
