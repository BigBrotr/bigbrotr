-- What the rule of what is kept took of each month since that month was last counted from nothing: the kinds as runs, between which
-- times, and whether it is the month whole: of all kinds but those of partition 2 (65,531). A kind that the rule does not keep it
-- took only from the months that had begun then.
WITH arrayMap(n -> (toUInt32(toYYYYMM(toDate('2020-01-01') + toIntervalMonth(n))),
                    toUInt64(toUnixTimestamp(toStartOfDay(toDate('2020-01-01') + toIntervalMonth(n), 'UTC'))),
                    toUInt64(toUnixTimestamp(toStartOfDay(toDate('2020-01-01') + toIntervalMonth(n + 1), 'UTC')))), range(240)) AS dated,
     arrayConcat([(0, 0, 1577836800), (1, 2208988800, 18446744073709551615)], dated) AS months
SELECT its.1 AS month, min(greatest(created_from, its.2)) AS since, max(least(created_to, its.3)) AS until, kinds,
       since = its.2 AND until = its.3 AND arraySum(k -> toUInt32(k.2) - k.1 + 1, kinds) = 65531 AS is_whole
FROM (SELECT * FROM not_read FINAL WHERE why = 'rule') AS taken ARRAY JOIN months AS its
LEFT JOIN (SELECT toUInt32(month) AS again, max(ended) AS counted_at FROM counted WHERE month IS NOT NULL GROUP BY again) AS c
  ON c.again = its.1
WHERE created_from < its.3 AND created_to > its.2 AND its.2 < toUnixTimestamp(at) AND at > counted_at
GROUP BY its, kinds
ORDER BY since, kinds
