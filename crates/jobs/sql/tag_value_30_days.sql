-- The values that most pubkeys used in the 30 days up to {day}: at most 1,000 of each tag. Ids and pubkeys are no values here. Of a proxy
-- it is the protocol, of t the word in lower case; the tag '' has the hosts of files (imeta, url). What was said before is taken away.
-- One thread: what does not fit in the memory goes to the disk, and each thread that reads it back needs memory of its own.
INSERT INTO tag_value_30_days (number, month, tag, value, events, pubkeys)
WITH found AS (
  SELECT x.1 AS tag, x.2 AS value, pubkey, count() AS n
  FROM events FINAL
  ARRAY JOIN arrayDistinct(arrayConcat(
    arrayMap(t -> (substringUTF8(t[1], 1, 64), substringUTF8(multiIf(t[1] = 't', lowerUTF8(t[2]), t[1] = 'proxy', lowerUTF8(t[3]), t[2]), 1, 64)),
             arrayFilter(t -> NOT match(t[2], '^[0-9a-f]{64}$'), tags)),
    arrayMap(url -> ('', substringUTF8(lowerUTF8(domain(url)), 1, 64)),
             arrayConcat(arrayMap(t -> t[2], arrayFilter(t -> t[1] = 'url', tags)),
                         arrayMap(t -> substring(arrayFirst(part -> startsWith(part, 'url '), t), 5), arrayFilter(t -> t[1] = 'imeta', tags)))))) AS x
  WHERE created_at BETWEEN ({day:UInt16} - 29) * 86400 AND {day:UInt16} * 86400 + 86399 AND insert_day <= {day:UInt16} AND x.2 != ''
  GROUP BY tag, value, pubkey)
SELECT {number:UInt32}, toYYYYMM(toDate({day:UInt16})), tag, value, sum(e) AS events, sum(p) AS pubkeys
FROM (
  SELECT tag, value, toInt64(sum(n)) AS e, toInt64(count()) AS p FROM found GROUP BY tag, value
  ORDER BY p DESC, e DESC, tag, value LIMIT 1000 BY tag LIMIT 200000
  UNION ALL
  SELECT tag, value, -events, -pubkeys FROM tag_value_30_days
  WHERE month = toYYYYMM(toDate({day:UInt16})) AND number IN {stand:Array(UInt32)})
GROUP BY tag, value HAVING events != 0 OR pubkeys != 0
SETTINGS max_threads = 1
