-- `bb.restricted_served` at a cut (docs/spec/data.md#export).
-- Relays that a public folder gives one name, the secret paths of a host, are one relay: `one` has the least id of each.
WITH (SELECT (groupArray(id), groupArray(least_id)) FROM (
        SELECT id, min(id) OVER (PARTITION BY url) AS least_id FROM (
{{urls}}
        )) WHERE id != least_id) AS one
SELECT t.relay AS k1, toUInt16(t.month) AS k2, t.kind AS k3, 135 AS weight, toUInt16(0) AS src, toUInt64(0) AS created_at,
       r.url AS relay, t.month AS month, t.kind AS kind, t.events AS events, toDate({as_of:UInt16}) AS as_of
FROM (SELECT transform(s.relay, one.1, one.2, s.relay) AS relay, s.month AS month, kind, sum(s.events) AS events
      FROM restricted_served AS s FINAL WHERE ins <= {as_of:UInt16} GROUP BY relay, month, kind) AS t
INNER JOIN (
{{urls}}
) AS r ON r.id = t.relay
