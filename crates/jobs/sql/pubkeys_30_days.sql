-- How many pubkeys signed so many events in the 30 days up to {day}, with the steps of pubkey_volume. What was said of the month of
-- {day} before is taken away, so the sum of the rows is the state of the last count.
INSERT INTO pubkeys_30_days (number, month, kind, step, pubkeys, events)
SELECT {number:UInt32}, toYYYYMM(toDate({day:UInt16})), kind, step, sum(p) AS pubkeys, sum(n) AS events
FROM (
  SELECT k AS kind, pubkey8, 1 AS p, sum(events) AS n, toUInt16(floor(4 * log2(n))) AS step
  FROM pubkey_day ARRAY JOIN [toInt32(kind), -1] AS k
  WHERE (number = {number:UInt32} OR number IN (SELECT number FROM counted_now)) AND day BETWEEN {day:UInt16} - 29 AND {day:UInt16}
  GROUP BY k, pubkey8 HAVING n > 0
  UNION ALL
  SELECT kind, toFixedString('', 8), -pubkeys, -events, step FROM pubkeys_30_days
  WHERE month = toYYYYMM(toDate({day:UInt16})) AND number IN (SELECT number FROM counted_now))
GROUP BY kind, step HAVING pubkeys != 0 OR events != 0
