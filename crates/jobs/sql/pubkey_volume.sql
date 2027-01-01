-- How many pubkeys signed so many events of a month, and how many these are together: of one kind, and of any (-1). Four steps for
-- each power of two: the share of the first hundred pubkeys is read from the highest steps.
INSERT INTO pubkey_volume (number, month, kind, step, pubkeys, events)
SELECT number, month, kind, toUInt16(floor(4 * log2(n))) AS step, sum(sign) AS pubkeys, sum(sign * n) AS events
FROM (
  SELECT number, side.1 AS sign, pubkey8, d.month AS month, k AS kind, sum(d.events) AS n
  FROM pubkeys_changed ARRAY JOIN [(-1, was), (1, now)] AS side ARRAY JOIN side.2 AS d ARRAY JOIN [toInt32(d.kind), -1] AS k
  WHERE number = {number:UInt32}
  GROUP BY number, sign, pubkey8, month, kind)
GROUP BY number, month, kind, step
