-- `bb.relay_kind_month` at a cut (docs/spec/data.md#export).
-- Relays that a public folder gives one name, the secret paths of a host, are one relay: `one` has the least id of each.
WITH (SELECT (groupArray(id), groupArray(least_id)) FROM (
        SELECT id, min(id) OVER (PARTITION BY url) AS least_id FROM (
{{urls}}
        )) WHERE id != least_id) AS one
SELECT t.relay AS k1, t.yyyymm AS k2, t.kind AS k3, 135 AS weight, toUInt16(0) AS src, toUInt64(0) AS created_at,
       r.url AS relay, toDateOrZero(toString(t.yyyymm * 100 + 1)) AS month, t.kind AS kind, t.events AS events,
       toDate({as_of:UInt16}) AS as_of
FROM (SELECT transform(m.relay, one.1, one.2, m.relay) AS relay, m.month AS yyyymm, kind, sum(n) AS events
      FROM relay_kind_month AS m FINAL WHERE ins <= {as_of:UInt16} GROUP BY relay, yyyymm, kind HAVING events > 0) AS t
INNER JOIN (
{{urls}}
) AS r ON r.id = t.relay
