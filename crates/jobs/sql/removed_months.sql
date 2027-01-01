-- The months, as partition values, that the record lost: `is_whole`, or only a part of one. Nobody can count what is gone
-- again, so its numbers stand as they are. A row of `not_read` is of all kinds but those of partition 2 (65,531), or of the
-- kinds that the rule does not keep: these it took only from the months that had begun then.
WITH arrayMap(n -> (toUInt32(toYYYYMM(toDate('2020-01-01') + toIntervalMonth(n))),
                    toUInt64(toUnixTimestamp(toStartOfDay(toDate('2020-01-01') + toIntervalMonth(n), 'UTC'))),
                    toUInt64(toUnixTimestamp(toStartOfDay(toDate('2020-01-01') + toIntervalMonth(n + 1), 'UTC')))), range(240)) AS dated,
     arrayConcat([(0, 0, 1577836800), (1, 2208988800, 18446744073709551615)], dated) AS months
SELECT m, toBool(max(is_whole)) AS is_whole
FROM (
  SELECT arrayJoin(JSONExtract(arg, 'Array(UInt32)')) AS m, true AS is_whole FROM prune_log FINAL WHERE what IN ('months', 'keep')
  UNION ALL
  SELECT month.1, created_from <= month.2 AND created_to >= month.3 AND arraySum(k -> toUInt32(k.2) - k.1 + 1, kinds) = 65531
  FROM not_read FINAL ARRAY JOIN months AS month
  WHERE why = 'rule' AND created_from < month.3 AND created_to > month.2 AND month.2 < toUnixTimestamp(at))
GROUP BY m
ORDER BY m
