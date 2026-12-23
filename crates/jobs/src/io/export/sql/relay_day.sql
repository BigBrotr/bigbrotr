-- `bb.relay_day` at a cut (docs/spec/data.md#export).
-- Relays that a public folder gives one name, the secret paths of a host, are one relay: `one` has the least id of each.
WITH (SELECT (groupArray(id), groupArray(least_id)) FROM (
        SELECT id, min(id) OVER (PARTITION BY url) AS least_id FROM (
{{urls}}
        )) WHERE id != least_id) AS one
SELECT t.relay AS k1, toUInt16(t.day) AS k2, 135 AS weight, toUInt16(0) AS src, toUInt64(0) AS created_at,
       r.url AS relay, t.day AS day, t.events AS events, toDate({as_of:UInt16}) AS as_of
FROM (SELECT transform(d.relay, one.1, one.2, d.relay) AS relay, day, sum(n) AS events FROM relay_day AS d FINAL
      WHERE ins <= {as_of:UInt16} GROUP BY relay, day HAVING events > 0) AS t
INNER JOIN (
{{urls}}
) AS r ON r.id = t.relay
