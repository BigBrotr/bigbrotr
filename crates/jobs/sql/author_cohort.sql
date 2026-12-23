-- What the authors of each month did before and after it (docs/spec/statistics.md#author-cohort), for the authors of the
-- chunk {c} of {chunks}, from author_day: the active days from 2020 to the end of the last month that ended before the
-- insert day {d}, without the months {without}. The view sums the chunks.
INSERT INTO author_cohort_next
WITH toStartOfMonth(toDate({d:UInt16})) AS run_month,
months AS (
  SELECT pk8, toStartOfMonth(day) AS m, uniqExact(day) AS days FROM author_day
  WHERE cityHash64(pk8) % {chunks:UInt64} = {c:UInt64} AND day >= '2020-01-01' AND day < run_month
    AND NOT has({without:Array(UInt32)}, toYYYYMM(day))
  GROUP BY pk8, m),
authors AS (SELECT arraySort(groupArray((m, days))) AS ms FROM months GROUP BY pk8)
SELECT cell.1 AS class, cell.2 AS month, cell.3 AS key, count(), {d:UInt16}
FROM authors
ARRAY JOIN arrayConcat(
  arrayMap(x -> ('cohort', x.1, formatDateTime(ms[1].1, '%Y-%m')), ms),
  arrayMap((x, i) -> ('flow', x.1, multiIf(i = 1, 'new', ms[i - 1].1 = addMonths(x.1, -1), 'stayed', 'returned')),
           ms, arrayEnumerate(ms)),
  arrayMap(x -> ('flow', addMonths(x.1, 1), 'left'),
           arrayFilter((x, i) -> addMonths(x.1, 1) < run_month AND (i = length(ms) OR ms[i + 1].1 != addMonths(x.1, 1)),
                       ms, arrayEnumerate(ms))),
  arrayMap(x -> ('days', x.1, multiIf(x.2 = 1, '1', x.2 <= 3, '2-3', x.2 <= 7, '4-7', x.2 <= 15, '8-15', '16+')), ms),
  [('first_month', ms[1].1, multiIf(length(ms) = 1 AND ms[1].2 = 1, 'one_day', length(ms) = 1, 'one_month', 'more'))]) AS cell
GROUP BY class, month, key
