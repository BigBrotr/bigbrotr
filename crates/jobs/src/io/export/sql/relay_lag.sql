-- `bb.relay_lag` at a cut (docs/spec/data.md#export).
-- Relays that a public folder gives one name, the secret paths of a host, are one relay: `one` has the least id of each.
WITH (SELECT (groupArray(id), groupArray(least_id)) FROM (
        SELECT id, min(id) OVER (PARTITION BY url) AS least_id FROM (
{{urls}}
        )) WHERE id != least_id) AS one
SELECT t.relay AS k1, t.yyyymm AS k2, t.b AS k3, 135 AS weight, toUInt16(0) AS src, toUInt64(0) AS created_at,
       r.url AS relay, toDateOrZero(toString(t.yyyymm * 100 + 1)) AS month, intDiv(t.end, 2) AS from_ms,
       t.end AS to_ms, t.events AS events, toDate({as_of:UInt16}) AS as_of
FROM (SELECT transform(l.relay, one.1, one.2, l.relay) AS relay, l.month AS yyyymm, b, sum(n) AS events,
             bitShiftLeft(toUInt64(1), toUInt8(b)) AS end
      FROM relay_lag AS l FINAL WHERE ins <= {as_of:UInt16} GROUP BY relay, yyyymm, b HAVING events > 0) AS t
INNER JOIN (
{{urls}}
) AS r ON r.id = t.relay
