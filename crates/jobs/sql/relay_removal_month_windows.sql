-- What the audits of the insert days {d1} to {d2} say of a window and not of an event, for the windows that begin at {a} to
-- {b}, into relay_removal_month_part (docs/spec/statistics.md#relay-removal-month): the events below a horizon, and the
-- ids of one pass over the windows.
INSERT INTO relay_removal_month_part (relay, month, w_month, ins, retention, audited)
SELECT dictGetOrDefault('canon', 'canonical', toUInt64(address), address) AS relay, toYYYYMM(ended) AS month,
       toYYYYMM(toDateTime(least(t_from, 4294967295))) AS w_month, ins,
       sum(below), sum(ids)
FROM (
  -- a row can be there twice (docs/spec/data.md#equal-rows)
  SELECT DISTINCT relay AS address, at AS ended, ins, t_from, n AS below, 0 AS ids, session, skipped
  FROM retention
  WHERE t_from BETWEEN {a:UInt64} AND {b:UInt64} AND ins BETWEEN {d1:UInt16} AND {d2:UInt16}
  UNION ALL
  SELECT relay, ended, ins, t_from, 0, compared, id, []
  FROM sessions FINAL
  WHERE method = 'neg' AND status = 'ok' AND compared > 0 AND t_from BETWEEN {a:UInt64} AND {b:UInt64}
    AND ins BETWEEN {d1:UInt16} AND {d2:UInt16}
)
WHERE below + ids > 0
GROUP BY relay, month, w_month, ins
