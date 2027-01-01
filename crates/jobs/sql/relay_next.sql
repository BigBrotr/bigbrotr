-- Two rows: as relay 0 how many events of the round {round} are on none of the relays {had}, and the relay that has the most of them, of two
-- that have as many the one with the lower number.
SELECT relay, count() AS events
FROM relays_left ARRAY JOIN arrayPushFront(relays, 0) AS relay
WHERE number = {number:UInt32} AND round = {round:UInt32} AND NOT hasAny(relays, {had:Array(UInt32)})
GROUP BY relay ORDER BY events DESC, relay LIMIT 2
