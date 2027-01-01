-- Of the events of the 30 days up to {day}: how many have a tag of each name, from how many pubkeys, and with how many different
-- values, which alone are about. What was said of the month of {day} before is taken away.
-- One thread: what does not fit in the memory goes to the disk, and each thread that reads it back needs memory of its own.
INSERT INTO tag_30_days (number, month, tag, events, pubkeys, tag_values)
SELECT {number:UInt32}, toYYYYMM(toDate({day:UInt16})), tag, sum(e) AS events, sum(p) AS pubkeys, sum(v) AS tag_values
FROM (
  SELECT tag, toInt64(sum(n)) AS e, toInt64(count()) AS p, toInt64(uniqMerge(of_pubkey)) AS v
  FROM (
    SELECT t.1 AS tag, pubkey, countIf(nth = 1) AS n, uniqState(t.2) AS of_pubkey
    FROM (
      SELECT pubkey, arrayMap(t -> (substringUTF8(t[1], 1, 64), t[2]), arrayFilter(t -> notEmpty(t), tags)) AS named
      FROM events FINAL
      WHERE created_at BETWEEN ({day:UInt16} - 29) * 86400 AND {day:UInt16} * 86400 + 86399 AND insert_day <= {day:UInt16})
    ARRAY JOIN named AS t, arrayEnumerateUniq(named.1) AS nth
    GROUP BY tag, pubkey)
  GROUP BY tag
  UNION ALL
  SELECT tag, -events, -pubkeys, -tag_values FROM tag_30_days
  WHERE month = toYYYYMM(toDate({day:UInt16})) AND number IN {stand:Array(UInt32)})
GROUP BY tag HAVING events != 0 OR pubkeys != 0 OR tag_values != 0
SETTINGS max_threads = 1
