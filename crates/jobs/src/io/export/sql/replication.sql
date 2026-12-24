-- `bb.replication` at a cut (docs/spec/data.md#export). The parameters beside the cut are the denominators, one entry
-- for a month and its kinds from {kind} up to the {kind} of the next one; a month with none has no denominator. {share}
-- is the bits of a Float64, 2^64 - 1 for none.
SELECT t.yyyymm AS k1, t.kind AS k2, t.relays AS k3, 135 AS weight, toUInt16(0) AS src, toUInt64(0) AS created_at,
       toDateOrZero(toString(t.yyyymm * 100 + 1)) AS month, t.kind AS kind, t.relays AS relays,
       toUInt64(t.events) AS events, d.of.3 AS relays_collected, d.of.4 AS relays_covered,
       reinterpretAsFloat64(nullIf(d.of.5, 18446744073709551615)) AS weighted_share,
       CAST(d.of.6 AS Nullable(Bool)) AS low_coverage, toDate({as_of:UInt16}) AS as_of
FROM (SELECT m.month AS yyyymm, kind, k AS relays, sum(delta) AS events FROM replication AS m FINAL
      WHERE ins <= {as_of:UInt16} GROUP BY yyyymm, kind, relays HAVING events != 0) AS t
ASOF LEFT JOIN (
  SELECT arrayJoin(arrayZip({month:Array(UInt32)}, {kind:Array(UInt16)}, {collected:Array(Nullable(UInt64))},
                            {covered:Array(Nullable(UInt64))}, {share:Array(Nullable(UInt64))},
                            {low:Array(Nullable(UInt8))})) AS of,
         of.1 AS yyyymm, of.2 AS kind) AS d
  ON d.yyyymm = t.yyyymm AND t.kind >= d.kind
SETTINGS join_use_nulls = 0
