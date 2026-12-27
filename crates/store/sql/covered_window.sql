-- What says how complete the history of the created_at window [{from}, {to}) is now; the rule is in coverage/window.rs.
-- It stands beside each count, so it is plain rows of small tables: to plan the rule here costs more than to read them.
-- It is one statement, so that no epoch and no closed day comes between two of the tables.
-- Rows by `part`, each of a canonical relay, and few of each however many windows its sessions wrote:
--   span: of one access and method: the seconds of the asked window that its windows cover together, and the kinds that
--         one of them did not ask for: up to the last day that `coverage_span` has closed from there, the days since
--         then from `session_span`. n: 1 when a session of those days found an event in a window that starts before {to}
--   read: collect read the relay since {from}: at its last session or try, or now, in a session that is open
--   held: n: the created_at of the oldest event of an address of it
--   gone: covered: the seconds of the asked window below the horizons that the audits of it found, those of one kind
--         alone apart, by kind
-- {relay}: the one canonical relay that is asked for, 0 for all.
WITH (SELECT max(done_ins) FROM derived_state FINAL WHERE tbl = 'coverage_span') AS closed
SELECT part, dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS canonical,
       intervalLengthSumArray(arrayMap(s -> greatest(s.1, {from:UInt64}), spans), arrayMap(s -> least(s.2, {to:UInt64}), spans)) AS covered,
       groupUniqArrayArray(arrayFlatten(spans.3)) AS skipped, if(part = 'held', min(n), max(n)) AS n, kind
FROM (
  SELECT 'span' AS part, relay, toUInt8(access) AS access, toUInt8(method) AS method,
         arrayFilter(s -> s.1 < {to:UInt64} AND s.2 > {from:UInt64}, spans) AS spans, toUInt64(0) AS n,
         CAST(NULL, 'Nullable(UInt16)') AS kind
  FROM coverage_span FINAL WHERE closed > 0
  UNION ALL
  SELECT 'span', relay, toUInt8(access), toUInt8(method),
         -- a session that covered nothing and found an event has an empty window
         arrayMap(s -> (s.1, s.2, s.3), arrayFilter(s -> s.1 < s.2 AND s.1 < {to:UInt64} AND s.2 > {from:UInt64}, spans)),
         arrayExists(s -> s.1 < {to:UInt64} AND s.4 = 1, spans), NULL
  FROM session_span WHERE day > closed
  UNION ALL
  SELECT 'read', relay, 0, 0, [], 0, NULL FROM collect_span GROUP BY relay
  HAVING max(last_at) >= toDateTime64(toUInt32(least({from:UInt64}, 4294967295)), 3, 'UTC')
      OR (max(live) AS l).1 > 0 AND l.2 = 0 OR (max(history) AS h).1 > 0 AND h.2 = 0
  UNION ALL
  SELECT 'held', relay, 0, 0, [], first_ca, NULL FROM relay_span
  UNION ALL
  SELECT 'gone', relay, 0, 0, [(t_from, t_min, [])], 0, kind FROM retention
  WHERE t_from < t_min AND t_from < {to:UInt64} AND t_min > {from:UInt64})
WHERE {relay:UInt32} = 0 OR canonical = {relay:UInt32}
GROUP BY part, canonical, access, method, kind
