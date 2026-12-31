-- The headline values of the closed insert day {d}, of the names {names}: one SELECT per name over the views, with the
-- kind-less coverage of the month in which its period starts (docs/spec/statistics.md#headline-log). The last ended day
-- is {d} itself; the last ended week and month are those before the ones of {d}. A period of which the view has no row,
-- and a value that is NULL, have no row. {kept_from}: the first day of the oldest month that the totals of authors cover.
-- A name that has its rows of the day gets none.
INSERT INTO headline_log (insert_day, name, start, value, relays_covered, relays_collected, low_coverage, at)
WITH
  toDate({d:UInt16}) AS cut,
  toStartOfMonth(cut) AS this_month,
  [addMonths(this_month, -1), addMonths(this_month, -2)] AS months,
  [toMonday(cut) - 7, toMonday(cut) - 14] AS weeks,
  [cut, cut - 1] AS days,
  toDate('1970-01-01') AS of_all_time
SELECT cut, h.name, h.start, assumeNotNull(h.value), ifNull(c.covered, 0), ifNull(c.collected, 0), ifNull(c.low, 0),
       fromUnixTimestamp64Milli({sent_ms:Int64})
FROM (
  SELECT 'events_total' AS name, of_all_time AS start, toNullable(toFloat64(sum(events))) AS value, of_all_time AS month
  FROM bb.seen_day HAVING count() > 0
  UNION ALL
  SELECT 'received_bytes_total' AS name, of_all_time, sum(received_bytes), of_all_time
  FROM bb.seen_day HAVING count() > 0
  UNION ALL
  -- 0: no arrival was recorded, for the record has events
  SELECT 'events_on_relays_total' AS name, of_all_time, sum(events_on_relays), of_all_time
  FROM bb.seen_day HAVING sum(events_on_relays) > 0
  UNION ALL
  SELECT 'authors_total' AS name, toDate({kept_from:UInt16}), sumIf(authors, metric = 'events'), of_all_time
  FROM bb.author_dist HAVING count() > 0
  UNION ALL
  SELECT 'authors_one_event' AS name, toDate({kept_from:UInt16}), sumIf(authors, metric = 'events' AND value_max = 1), of_all_time
  FROM bb.author_dist HAVING count() > 0
  UNION ALL
  SELECT 'one_time_keys' AS name, toDate({kept_from:UInt16}), sumIf(authors, metric = 'one_time_keys'), of_all_time
  FROM bb.author_dist HAVING count() > 0
  UNION ALL
  SELECT 'events_day' AS name, day, sum(events), toStartOfMonth(day)
  FROM bb.kind_day WHERE has(days, day) GROUP BY day
  UNION ALL
  SELECT 'events_month' AS name, toStartOfMonth(day) AS start, sum(events), start
  FROM bb.kind_day WHERE has(months, toStartOfMonth(day)) GROUP BY start
  UNION ALL
  SELECT 'authors_day' AS name, start, authors, toStartOfMonth(start)
  FROM bb.active_authors WHERE period = 'day' AND has(days, start)
  UNION ALL
  SELECT 'authors_week' AS name, start, authors, toStartOfMonth(start)
  FROM bb.active_authors WHERE period = 'week' AND has(weeks, start)
  UNION ALL
  SELECT 'authors_month' AS name, start, authors, start
  FROM bb.active_authors WHERE period = 'month' AND has(months, start)
  UNION ALL
  SELECT 'authors_new_month' AS name, month, authors, month
  FROM bb.author_cohort WHERE class = 'flow' AND key = 'new' AND has(months, month)
  UNION ALL
  SELECT 'authors_two_days_month' AS name, month, sumIf(authors, key != '1'), month
  FROM bb.author_cohort WHERE class = 'days' AND has(months, month) GROUP BY month
  UNION ALL
  SELECT 'authors_note_month' AS name, month, authors, month
  FROM bb.author_volume_month WHERE scope = 'kind' AND kind = 1 AND events_min IS NULL AND has(months, month)
  UNION ALL
  SELECT 'relays_month' AS name, month, count(), month
  FROM bb.holder_month WHERE dim = 'rank' AND has(months, month) GROUP BY month
  UNION ALL
  SELECT 'relays_half' AS name, month, min(position), month
  FROM bb.relay_cover WHERE share_cum >= 0.5 AND has(months, month) GROUP BY month
  UNION ALL
  SELECT 'relays_90' AS name, month, min(position), month
  FROM bb.relay_cover WHERE share_cum >= 0.9 AND has(months, month) GROUP BY month
  UNION ALL
  SELECT 'one_relay_share' AS name, month, one_relay_share, month
  FROM bb.replication_summary WHERE kind = 1 AND has(months, month)
  UNION ALL
  SELECT 'relays_p50' AS name, month, relays_p50, month
  FROM bb.replication_summary WHERE kind = 1 AND has(months, month)
  UNION ALL
  SELECT 'relays_answered' AS name, day, relays, of_all_time
  FROM bb.relay_census_day WHERE scope = 'answered' AND dim = 'all' AND has(days, day)) AS h
LEFT JOIN (SELECT month, covered, collected, low FROM bigbrotr.month_coverage WHERE month >= addMonths(this_month, -2)) AS c
       ON c.month = h.month
WHERE has({names:Array(String)}, h.name) AND isFinite(h.value)
  AND h.name NOT IN (SELECT name FROM headline_log WHERE insert_day = cut)
