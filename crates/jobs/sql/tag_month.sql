-- How many events have a tag of each name, by kind, and how many such tags they have together.
INSERT INTO tag_month (number, month, tag, kind, events, tags)
SELECT {number:UInt32} AS number, multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1, toYYYYMM(toDateTime(created_at, 'UTC'))) AS month,
       tag, kind, countIf(nth = 1) AS events, count() AS tags
FROM (
  SELECT created_at, kind, arrayMap(t -> substringUTF8(t[1], 1, 64), arrayFilter(t -> notEmpty(t), tags)) AS names
  FROM events FINAL
  WHERE insert_day BETWEEN {from:UInt16} AND {day:UInt16} AND created_at BETWEEN {a:UInt64} AND {b:UInt64}
    AND toUInt32(_partition_id) NOT IN {closed:Array(UInt32)})
ARRAY JOIN names AS tag, arrayEnumerateUniq(names) AS nth
WHERE month NOT IN {again:Array(UInt32)}
GROUP BY month, tag, kind
