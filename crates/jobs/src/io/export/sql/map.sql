-- The newest version of the relay map in the record, and how many addresses the loaded map gives another relay.
SELECT max(newest) AS version,
       countIf(relay_id != dictGetOrDefault('relay_of_url_now', 'relay_id', toUInt64(relay_url_id), toUInt32(0))) AS stale
FROM (SELECT c.relay_url_id AS relay_url_id, max(c.version) AS newest, argMax(c.relay_id, c.version) AS relay_id
      FROM relay_of_url AS c GROUP BY c.relay_url_id)
