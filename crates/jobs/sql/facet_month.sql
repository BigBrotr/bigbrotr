-- What events are like: how long their text is (the number of bits of its bytes), what a short text note is, and what a report says.
INSERT INTO facet_month (number, month, facet, kind, value, events)
SELECT {number:UInt32} AS number, multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1, toYYYYMM(toDateTime(created_at, 'UTC'))) AS month,
       f.1 AS facet, kind, f.2 AS value, count() AS events
FROM events FINAL
ARRAY JOIN arrayConcat(
  [('length', toString(if(content_len = 0, 0, toUInt8(log2(content_len)) + 1)))],
  if(kind = 1, [('note', multiIf(arrayExists(t -> t[1] = 'e' AND t[4] != 'mention', tags), 'reply', arrayExists(t -> t[1] = 'q', tags), 'quote', 'note'))], []),
  if(kind = 1984, arrayDistinct(arrayMap(t -> ('report', substringUTF8(lowerUTF8(t[3]), 1, 32)), arrayFilter(t -> t[1] IN ('p', 'e') AND t[3] != '', tags))), [])) AS f
WHERE insert_day BETWEEN {from:UInt16} AND {day:UInt16} AND created_at BETWEEN {a:UInt64} AND {b:UInt64}
  AND toUInt32(_partition_id) NOT IN {closed:Array(UInt32)} AND month NOT IN {again:Array(UInt32)}
  AND NOT arrayExists(t -> created_at >= t.1 AND created_at < t.2 AND arrayExists(k -> kind BETWEEN k.1 AND k.2, t.3),
                      CAST({taken:String}, 'Array(Tuple(UInt64, UInt64, Array(Tuple(UInt16, UInt16))))'))
GROUP BY month, facet, kind, value
