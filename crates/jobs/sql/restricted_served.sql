-- The events of the kinds {restricted} that a relay gave this installation with no AUTH, by the insert day, one of {d1}
-- to {d2}, on which it first did (docs/spec/statistics.md#restricted-served), from day_pairs. A pair that was only
-- announced, or served after AUTH, has la = 0.
INSERT INTO restricted_served_next
SELECT relay,
       multiIf(created_at < 1577836800, toDate('1970-01-01'), created_at >= 2208988800, toDate('2040-01-01'),
               toStartOfMonth(toDateTime(created_at, 'UTC'))) AS month,
       kind, la, count()
FROM day_pairs
WHERE la BETWEEN greatest({d1:UInt16}, 1) AND {d2:UInt16} AND readded = 0 AND has({restricted:Array(UInt16)}, kind)
GROUP BY relay, month, kind, la
