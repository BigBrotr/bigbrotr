-- How many events of each kind were written in each hour, and the bytes of their text.
INSERT INTO kind_hour (number, month, kind, day, hour, events, bytes)
SELECT {number:UInt32} AS number, multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1, toYYYYMM(toDateTime(created_at, 'UTC'))) AS month,
       kind, intDiv(least(created_at, 4294967295), 86400) AS day, intDiv(least(created_at, 4294967295), 3600) % 24 AS hour,
       count() AS events, sum(content_len) AS bytes
FROM events FINAL
WHERE insert_day BETWEEN {from:UInt16} AND {day:UInt16} AND created_at BETWEEN {a:UInt64} AND {b:UInt64}
  AND toUInt32(_partition_id) NOT IN {closed:Array(UInt32)} AND month NOT IN {again:Array(UInt32)}
  AND NOT arrayExists(t -> created_at >= t.1 AND created_at < t.2 AND arrayExists(k -> kind BETWEEN k.1 AND k.2, t.3),
                      CAST({taken:String}, 'Array(Tuple(UInt64, UInt64, Array(Tuple(UInt16, UInt16))))'))
GROUP BY month, kind, day, hour
