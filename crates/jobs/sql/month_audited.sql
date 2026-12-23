-- What the month tables of docs/spec/statistics.md#v08 read, per month of created_at, as partition value: five counts,
-- each of the rows up to the insert day {d} and of those up to the last run of the month, the insert day at its place in
-- {runs}, 0 for a month that {months} lacks (docs/spec/statistics.md#monthly-hold). In their order: the (event, relay)
-- pairs, those that came again too; the transitions and the samples of events of the month; the horizons and the ok
-- history sessions whose window holds a part of it. A row that the engine did not merge yet counts twice in both. A
-- month with no pair has no event to count.
WITH
  toDateTime64(toDate({d:UInt16}) + 1, 3, 'UTC') AS cut,
  -- the months in their order: 0 the time before 2020, 1 to 240, 241 the time from 2040
  t -> multiIf(t < 1577836800, 0, t >= 2208988800, 241,
               toRelativeMonthNum(toDateTime(least(t, 4294967295), 'UTC')) - toRelativeMonthNum(toDate('2020-01-01')) + 1) AS place_of
SELECT multiIf(place = 0, 0, place = 241, 1, toYYYYMM(addMonths(toDate('2020-01-01'), place - 1))) AS month,
       arrayZip(sumForEach(arrayMap(i -> if(i = input, n, 0), range(5))),
                sumForEach(arrayMap(i -> if(i = input AND day <= {runs:Array(UInt16)}[indexOf({months:Array(UInt32)}, month)], n, 0),
                                    range(5)))) AS inputs,
       toUInt64(0) AS names
FROM (
  SELECT 0 AS input, place_of(toUInt64(toUInt16(r.day)) * 86400) AS place, ins AS day, sum(n + readded) AS n
  FROM relay_day AS r FINAL WHERE ins <= {d:UInt16} GROUP BY place, ins
  UNION ALL
  SELECT 1, place_of(created_at) AS place, toUInt16(toDate(at, 'UTC')) AS day, count()
  FROM transitions WHERE at < cut GROUP BY place, day
  UNION ALL
  SELECT 2, place_of(created_at) AS place, toUInt16(toDate(asked_at, 'UTC')) AS day, count()
  FROM samples WHERE asked_at < cut GROUP BY place, day
  UNION ALL
  SELECT input, arrayJoin(range(place_of(t_from), place_of(toUInt64(t_to - 1)) + 1)) AS place, day, sum(rows)
  FROM (
    SELECT 3 AS input, t_from, t_min AS t_to, toUInt16(toDate(at, 'UTC')) AS day, 1 AS rows
    FROM retention WHERE at < cut AND t_from < t_min
    UNION ALL
    SELECT 4, t_from, t_to, toUInt16(toDate(ended, 'UTC')), 1
    FROM sessions WHERE method IN ('req', 'neg') AND status = 'ok' AND t_from < t_to AND ended < cut)
  GROUP BY input, place, day)
GROUP BY place
HAVING inputs[1].1 > 0
ORDER BY place
