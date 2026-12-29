-- What the audits of the insert days {d1} to {d2} say of a window and not of an event, for the windows that begin at {a} to
-- {b}, into relay_removal_month_part (docs/spec/statistics.md#relay-removal-month): the events below a horizon, and the
-- ids of one pass over the windows.
INSERT INTO relay_removal_month_part (relay, month, w_month, ins, retention, audited)
WITH
  -- a pass goes down a month, so a part above the one before it begins the next pass. No pass takes more than 7 days
  -- (docs/spec/collect.md#audit-schedule)
  parts AS (
    SELECT relay, id, started, ended, ins, compared, toYYYYMM(toDateTime(least(t_from, 4294967295))) AS w_month,
           t_to > lagInFrame(t_from, 1, 0) OVER (PARTITION BY relay, w_month ORDER BY ended, id
                                                ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) AS begins
    FROM sessions FINAL
    WHERE method = 'neg' AND status = 'ok' AND compared > 0 AND t_from BETWEEN {a:UInt64} AND {b:UInt64}
      AND toUInt32(ins) + 8 >= {d1:UInt16} AND ins <= {d2:UInt16}),
  passes AS (
    SELECT relay, id, started, ended, ins, compared, w_month, sum(begins) OVER (PARTITION BY relay, w_month ORDER BY ended, id) AS pass
    FROM parts),
  -- the ids of a pass up to each of its parts, those of the days before too
  counted AS (
    SELECT relay, started, ins, w_month, sum(compared) OVER (PARTITION BY relay, w_month, pass ORDER BY ended, id) AS ids
    FROM passes)
SELECT dictGetOrDefault('canon', 'canonical', toUInt64(address), address) AS relay, month, w_month, ins, sum(below), sum(ids)
FROM (
  SELECT relay AS address, toYYYYMM(at) AS month, toYYYYMM(toDateTime(least(t_from, 4294967295))) AS w_month, ins,
         sum(n) AS below, 0 AS ids
  -- a row can be there twice (docs/spec/data.md#equal-rows)
  FROM (SELECT DISTINCT relay, at, ins, t_from, n, session, skipped FROM retention
        WHERE t_from BETWEEN {a:UInt64} AND {b:UInt64} AND ins BETWEEN {d1:UInt16} AND {d2:UInt16})
  GROUP BY address, month, w_month, ins
  UNION ALL
  -- the month of the start, as that of `at` in the rows that the audit wrote
  SELECT relay, toYYYYMM(started) AS month, w_month, ins, 0, max(counted.ids)
  FROM counted WHERE ins BETWEEN {d1:UInt16} AND {d2:UInt16}
  GROUP BY relay, month, w_month, ins
)
WHERE below + ids > 0
GROUP BY relay, month, w_month, ins
