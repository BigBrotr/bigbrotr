-- The months of created_at, as partition values, of which an audit says something: the ids that it compared in its window,
-- a horizon, an event that was gone or came back (docs/spec/statistics.md#relay-removal-month).
SELECT DISTINCT month
FROM (
  SELECT multiIf(t_from < 1577836800, 0, t_from >= 2208988800, 1,
                 toYYYYMM(toDateTime(least(t_from, 4294967295)))) AS month
  FROM (
    SELECT t_from FROM sessions WHERE method = 'neg' AND status = 'ok' AND compared > 0
    UNION ALL
    SELECT t_from FROM retention)
  UNION ALL
  SELECT DISTINCT toUInt32(_partition_id) FROM transitions)
