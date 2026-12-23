-- The newest version of the relay map in the record, and how many addresses the loaded map gives another relay.
SELECT max(newest) AS version,
       countIf(canonical != dictGetOrDefault('canon', 'canonical', toUInt64(relay), toUInt32(0))) AS stale
FROM (SELECT c.relay AS relay, max(c.version) AS newest, argMax(c.canonical, c.version) AS canonical
      FROM relay_canon AS c GROUP BY c.relay)
