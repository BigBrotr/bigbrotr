-- What the audits that ended on {d1} to {d2} found gone, back and compared, per canonical relay, audit month, month of
-- created_at from {a} to {b} and day (docs/spec/statistics.md#relay-removal-month): the gone rows by removal cause, the
-- events below a horizon in the month where the audited window begins, and the ids of one pass over the windows. The
-- causes read current and deletion as they are after the day {d2}. An event of a restricted kind counts for nothing.
INSERT INTO relay_removal_month_next
WITH toDateTime64(toDate({d1:UInt16}), 3, 'UTC') AS day_from, toDateTime64(toDate({d2:UInt16}) + 1, 3, 'UTC') AS cut
SELECT relay, toYYYYMM(ended) AS month, toYYYYMM(toDateTime(least(ca, 4294967295))) AS w_month,
       toUInt16(toDate(ended)) AS ins,
       sumIf(ids, what = 'retention') AS retention, sumIf(ids, what = 'superseded') AS superseded,
       sumIf(ids, what = 'deleted') AS deleted, sumIf(ids, what = 'expired') AS expired,
       sumIf(ids, what = 'unexplained') AS unexplained, sumIf(ids, what = 'back') AS back,
       sumIf(ids, what = 'audited') AS audited
FROM (
  SELECT relay, at AS ended, created_at AS ca, toString(cause) AS what, 1 AS ids
  FROM gone_causes(a = {a:UInt64}, b = {b:UInt64}, i = repeat('00', 32), j = repeat('ff', 32), kind_from = 0,
                   kind_to = 65535, author = '', since = day_from, until = cut)
  UNION ALL
  SELECT dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay), at, created_at, 'back', 1
  FROM transitions FINAL
  WHERE state = 'back' AND created_at BETWEEN {a:UInt64} AND {b:UInt64} AND at >= day_from AND at < cut
    AND (created_at, id) NOT IN (
      SELECT created_at, id FROM events
      WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64}
        AND kind IN (SELECT kind FROM kinds WHERE has(marks, 'restricted'))
        AND (created_at, id) IN (SELECT created_at, id FROM transitions
                                 WHERE state = 'back' AND created_at BETWEEN {a:UInt64} AND {b:UInt64}
                                   AND at >= day_from AND at < cut))
  UNION ALL
  SELECT dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay), at, t_from, 'retention', n
  FROM retention
  WHERE t_from BETWEEN {a:UInt64} AND {b:UInt64} AND at >= day_from AND at < cut
  UNION ALL
  SELECT dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay), ended, t_from, 'audited', compared
  FROM sessions FINAL
  WHERE method = 'neg' AND status = 'ok' AND compared > 0 AND t_from BETWEEN {a:UInt64} AND {b:UInt64}
    AND ended >= day_from AND ended < cut
)
WHERE ids > 0
GROUP BY relay, month, w_month, ins
