-- `bb.kind_day` at a cut (docs/spec/data.md#export).
SELECT toUInt16(t.day) AS k1, t.kind AS k2, 135 AS weight, toUInt16(0) AS src, toUInt64(0) AS created_at,
       t.day AS day, t.kind AS kind, nullIf(k.name, '') AS name, nullIf(toString(k.nip), '') AS nip,
       if(k.name = '', 'other', toString(k.family)) AS family, t.events AS events, t.bytes AS received_bytes,
       toDate({as_of:UInt16}) AS as_of
FROM (SELECT day, kind, sum(n) AS events, sum(d.bytes) AS bytes FROM kind_day AS d FINAL WHERE ins <= {as_of:UInt16}
      GROUP BY day, kind HAVING events > 0) AS t
LEFT JOIN kinds AS k ON k.kind = t.kind
SETTINGS join_use_nulls = 0
