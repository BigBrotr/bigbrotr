-- `bb.relay_removal_month` at a cut (docs/spec/data.md#export).
-- Relays that a public folder gives one name, the secret paths of a host, are one relay: `one` has the least id of each.
WITH (SELECT (groupArray(id), groupArray(least_id)) FROM (
        SELECT id, min(id) OVER (PARTITION BY url) AS least_id FROM (
{{urls}}
        )) WHERE id != least_id) AS one
SELECT t.relay AS k1, t.yyyymm AS k2, 135 AS weight, toUInt16(0) AS src, toUInt64(0) AS created_at,
       r.url AS relay, toDateOrZero(toString(t.yyyymm * 100 + 1)) AS month, t.retention AS retention,
       t.superseded AS superseded, t.deleted AS deleted, t.expired AS expired, t.unexplained AS unexplained,
       t.back AS back, t.audited AS audited, t.of_audited / nullIf(t.audited, 0) AS unexplained_share,
       toDate({as_of:UInt16}) AS as_of
FROM (SELECT transform(w.address, one.1, one.2, w.address) AS relay, w.yyyymm AS yyyymm, sum(w.retention) AS retention,
             sum(w.superseded) AS superseded, sum(w.deleted) AS deleted, sum(w.expired) AS expired,
             sum(w.unexplained) AS unexplained, sum(w.back) AS back, sum(w.pass) AS audited,
             sumIf(w.unexplained, w.pass > 0) AS of_audited
      FROM (SELECT d.relay AS address, d.month AS yyyymm, d.w_month AS w_month, sum(d.retention) AS retention,
                   sum(d.superseded) AS superseded, sum(d.deleted) AS deleted, sum(d.expired) AS expired,
                   sum(d.unexplained) AS unexplained, sum(d.back) AS back,
                   max(d.audited) AS pass   -- an audit visits one window many times in a month
            FROM relay_removal_month AS d FINAL WHERE d.ins <= {as_of:UInt16}
            GROUP BY address, yyyymm, w_month) AS w
      GROUP BY relay, yyyymm) AS t
INNER JOIN (
{{urls}}
) AS r ON r.id = t.relay
