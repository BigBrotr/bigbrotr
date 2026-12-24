-- `bb.delay_first` at a cut (docs/spec/data.md#export).
SELECT t.yyyymm AS k1, t.kind AS k2, t.b AS k3, toInt8(t.late) AS k4, 135 AS weight, toUInt16(0) AS src,
       toUInt64(0) AS created_at, toDateOrZero(toString(t.yyyymm * 100 + 1)) AS month, t.kind AS kind,
       if(t.b < 0, NULL, intDiv(t.end, 2)) AS from_s, if(t.b < 0, 0, t.end) AS to_s, toString(t.late) AS late,
       t.events AS events, toDate({as_of:UInt16}) AS as_of
FROM (SELECT d.month AS yyyymm, kind, b, late, sum(n) AS events,
             bitShiftLeft(toUInt64(1), toUInt8(greatest(b, 0))) AS end
      FROM delay_first AS d FINAL WHERE ins <= {as_of:UInt16} GROUP BY yyyymm, kind, b, late HAVING events > 0) AS t
