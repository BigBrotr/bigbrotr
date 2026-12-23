-- What the audits that ended on {d1} to {d2} say of a window and not of an event, for the windows that begin at {a} to
-- {b}, into relay_removal_month_part (docs/spec/statistics.md#relay-removal-month): the events below a horizon, and the
-- ids of one pass over the windows.
INSERT INTO relay_removal_month_part (relay, month, w_month, ins, retention, audited)
WITH toDateTime64(toDate({d1:UInt16}), 3, 'UTC') AS day_from, toDateTime64(toDate({d2:UInt16}) + 1, 3, 'UTC') AS cut
SELECT dictGetOrDefault('canon', 'canonical', toUInt64(address), address) AS relay, toYYYYMM(ended) AS month,
       toYYYYMM(toDateTime(least(t_from, 4294967295))) AS w_month, toUInt16(toDate(ended)) AS ins,
       sum(below), sum(ids)
FROM (
  SELECT relay AS address, at AS ended, t_from, n AS below, 0 AS ids
  FROM retention
  WHERE t_from BETWEEN {a:UInt64} AND {b:UInt64} AND at >= day_from AND at < cut
  UNION ALL
  SELECT relay, ended, t_from, 0, compared
  FROM sessions FINAL
  WHERE method = 'neg' AND status = 'ok' AND compared > 0 AND t_from BETWEEN {a:UInt64} AND {b:UInt64}
    AND ended >= day_from AND ended < cut
)
WHERE below + ids > 0
GROUP BY relay, month, w_month, ins
