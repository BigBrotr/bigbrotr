-- `bb.relay_first` at a cut (docs/spec/data.md#export).
-- Relays that a public folder gives one name, the secret paths of a host, are one relay: `one` has the least id of each.
WITH (SELECT (groupArray(id), groupArray(least_id)) FROM (
        SELECT id, min(id) OVER (PARTITION BY url) AS least_id FROM (
{{urls}}
        )) WHERE id != least_id) AS one
SELECT t.relay AS k1, toUInt16(t.month) AS k2, toInt8(t.declared) AS k3, 135 AS weight, toUInt16(0) AS src,
       toUInt64(0) AS created_at, r.url AS relay, t.month AS month, toString(t.declared) AS declared,
       t.arrived_first AS arrived_first, t.arrived_live AS arrived_live, toDate({as_of:UInt16}) AS as_of
FROM (SELECT transform(f.relay, one.1, one.2, f.relay) AS relay, f.month AS month, declared,
             sum(f.arrived_first) AS arrived_first, sum(f.arrived_live) AS arrived_live
      FROM relay_first AS f FINAL WHERE ins <= {as_of:UInt16} GROUP BY relay, month, declared) AS t
INNER JOIN (
{{urls}}
) AS r ON r.id = t.relay
