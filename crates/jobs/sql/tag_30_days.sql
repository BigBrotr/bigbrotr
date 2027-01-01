-- Of the events of the 30 days up to {day}: how many have a tag of each name, from how many pubkeys, and with how many different
-- values. What was said of the month of {day} before is taken away.
INSERT INTO tag_30_days (number, month, tag, events, pubkeys, tag_values)
SELECT {number:UInt32}, toYYYYMM(toDate({day:UInt16})), tag, sum(e) AS events, sum(p) AS pubkeys, sum(v) AS tag_values
FROM (
  SELECT substringUTF8(t[1], 1, 64) AS tag, toInt64(uniq(created_at, id)) AS e, toInt64(uniq(pubkey)) AS p, toInt64(uniq(t[2])) AS v
  FROM events FINAL ARRAY JOIN tags AS t
  WHERE created_at BETWEEN ({day:UInt16} - 29) * 86400 AND {day:UInt16} * 86400 + 86399 AND insert_day <= {day:UInt16} AND notEmpty(t)
  GROUP BY tag
  UNION ALL
  SELECT tag, -events, -pubkeys, -tag_values FROM tag_30_days
  WHERE month = toYYYYMM(toDate({day:UInt16})) AND number IN (SELECT number FROM counted_now))
GROUP BY tag HAVING events != 0 OR pubkeys != 0 OR tag_values != 0
