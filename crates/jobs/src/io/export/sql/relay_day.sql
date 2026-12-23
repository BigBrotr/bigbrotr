-- `bb.relay_day` at a cut (docs/spec/data.md#export).
SELECT t.relay AS k1, toUInt16(t.day) AS k2, 135 AS weight, toUInt16(0) AS src, toUInt64(0) AS created_at,
       r.url AS relay, t.day AS day, t.events AS events, toDate({as_of:UInt16}) AS as_of
FROM (SELECT relay, day, sum(n) AS events FROM relay_day FINAL WHERE ins <= {as_of:UInt16}
      GROUP BY relay, day HAVING events > 0) AS t
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM relays GROUP BY id) AS r ON r.id = t.relay
