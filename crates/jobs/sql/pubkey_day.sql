-- How many events of each kind a pubkey signed on each day. Every count of pubkeys is made from this one. A pubkey that signs one
-- event alone, as of a gift wrap, is nobody.
INSERT INTO pubkey_day (number, month, pubkey8, day, kind, events)
SELECT {number:UInt32} AS number, multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1, toYYYYMM(toDateTime(created_at, 'UTC'))) AS month,
       toFixedString(substring(pubkey, 1, 8), 8) AS pubkey8, intDiv(least(created_at, 4294967295), 86400) AS day, kind, count() AS events
FROM events FINAL
WHERE insert_day BETWEEN {from:UInt16} AND {day:UInt16} AND created_at BETWEEN {a:UInt64} AND {b:UInt64}
  AND toUInt32(_partition_id) NOT IN {closed:Array(UInt32)} AND month NOT IN {again:Array(UInt32)}
  AND NOT arrayExists(t -> created_at >= t.1 AND created_at < t.2 AND arrayExists(k -> kind BETWEEN k.1 AND k.2, t.3),
                      CAST({taken:String}, 'Array(Tuple(UInt64, UInt64, Array(Tuple(UInt16, UInt16))))'))
  AND kind NOT IN (SELECT kind FROM one_time_kinds)
GROUP BY month, pubkey8, day, kind
