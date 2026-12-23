-- `bb.relay_kind_month` at a cut (docs/spec/data.md#export).
SELECT t.relay AS k1, t.yyyymm AS k2, t.kind AS k3, 135 AS weight, toUInt16(0) AS src, toUInt64(0) AS created_at,
       r.url AS relay, toDateOrZero(toString(t.yyyymm * 100 + 1)) AS month, t.kind AS kind, t.events AS events,
       toDate({as_of:UInt16}) AS as_of
FROM (SELECT relay, m.month AS yyyymm, kind, sum(n) AS events FROM relay_kind_month AS m FINAL
      WHERE ins <= {as_of:UInt16} GROUP BY relay, yyyymm, kind HAVING events > 0) AS t
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM relays GROUP BY id) AS r ON r.id = t.relay
