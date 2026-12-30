-- What says how complete the history of the created_at window [{from}, {to}) is now; the rule is in coverage/window.rs,
-- for a read of one question and for a read of the whole time, which serve keeps. To plan the rule here costs more than
-- to read the rows. It is one statement, so that no epoch and no closed day comes between two of the tables.
-- Rows by `part`, each of a canonical relay. Windows that overlap or touch are one, so they are few however many the
-- sessions wrote: sorted, the start of one comes after the end that has its place, and its own end follows in `ends`.
--   span: of one access and method and of one set of skipped kinds: the windows that its sessions covered, up to the last
--         day that `coverage_span` has closed from there, the days since then from `session_span`. n: the first second of
--         a window of those days whose session found an event. A window of `coverage_span` ends at each saturated second of
--         its row and goes on after it; `session_span` does not have these seconds, so for a day or two they are covered
--   read: n: when collect read the relay last, Unix ms, the greatest number while a session is open
--   held: n: the created_at of the oldest event of an address of it
--   gone: the windows below the horizons that its audits found, those of one `kind` alone apart. A horizon with no kind
--         says nothing of the kinds that its audit did not ask (`retention.skipped`), and the rule takes the relay out for
--         these too: fewer relays covered, never more
-- {relay}: the one canonical relay that is asked for, 0 for all.
WITH (SELECT max(done_ins) FROM derived_state FINAL WHERE tbl = 'coverage_span') AS closed, 18446744073709551615 AS none,
     -- the last removal of months up to that day: its step wrote each row again without them, but for a relay that was left
     -- out (docs/spec/statistics.md#left-out), whose row still has them and says nothing until it is made
     (SELECT max(toUInt16(toDate(at, 'UTC'))) FROM prune_log FINAL
      WHERE what IN ('months', 'provenance', 'keep') AND toDate(at, 'UTC') <= toDate(closed)) AS last_removal,
     (x, y) -> x < y AND x < {to:UInt64} AND y > {from:UInt64} AS is_asked
SELECT part, dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS canonical, access, method, skipped,
       -- of the sorted starts `a` and the sorted ends `b`: a window ends where no other one is open
       arrayFilter((x, before, i) -> i = 1 OR x > before,
                   arraySort(groupArrayArray(arrayFilter(is_asked, froms, tos))) AS a,
                   arraySlice(arrayPushFront(b, 0), 1, length(b)),
                   arrayEnumerate(a)) AS starts,
       arrayFilter((x, next, i) -> i = length(b) OR next > x,
                   arraySort(groupArrayArray(arrayFilter((y, x) -> is_asked(x, y), tos, froms))) AS b,
                   arraySlice(arrayPushBack(a, 0), 2), arrayEnumerate(b)) AS ends,
       if(part = 'read', max(n), min(n)) AS n, kind
FROM (
  -- the starts and the ends of the spans and of the seconds between them, both sorted, in one array for each span
  SELECT 'span' AS part, relay, toUInt8(access) AS access, toUInt8(method) AS method, s.3 AS skipped,
         arrayMap(x -> x.1, of) AS froms, tos, none AS n, CAST(NULL, 'Nullable(UInt16)') AS kind
  FROM (
    SELECT relay, access, method, spans,
           arraySort(arrayConcat(arrayMap(s -> (s.1, 0), spans), arrayMap(x -> (x + 1, 1), holes))) AS all_from,
           arraySort(arrayConcat(arrayMap(s -> s.2, spans), holes)) AS all_to
    FROM coverage_span FINAL WHERE closed > 0 AND as_of >= last_removal)
  ARRAY JOIN spans AS s, arraySplit(x -> x.2 = 0, all_from) AS of, arraySplit((y, x) -> x.2 = 0, all_to, all_from) AS tos
  UNION ALL
  SELECT 'span', relay, toUInt8(access), toUInt8(method), s.3, [s.1], [s.2], if(s.4 = 1, s.1, none), NULL
  FROM session_span ARRAY JOIN spans AS s WHERE day > closed
  UNION ALL
  SELECT 'read', relay, 0, 0, [], [], [],
         if((max(live) AS l).1 > 0 AND l.2 = 0 OR (max(history) AS h).1 > 0 AND h.2 = 0,
            none, toUInt64(toUnixTimestamp64Milli(max(last_at)))), NULL
  FROM collect_span GROUP BY relay
  UNION ALL
  SELECT 'held', relay, 0, 0, [], [], [], first_ca, NULL FROM relay_span
  UNION ALL
  SELECT 'gone', relay, 0, 0, [], [t_from], [t_min], none, kind FROM retention)
WHERE {relay:UInt32} = 0 OR canonical = {relay:UInt32}
GROUP BY part, canonical, access, method, skipped, kind
