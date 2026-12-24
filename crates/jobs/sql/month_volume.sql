-- The events per month of created_at, 2020 to 2039, with an insert day up to {d}, and those up to the last run of the
-- month: the insert day at its place in {runs}, 0 for a month that {months} lacks
-- (docs/spec/statistics.md#author-volume-rerun). The kinds of one-time keys are left out, as in author_volume_month. `names` changes when
-- a release moves a kind that the month had at that run to another NIP or family.
SELECT e.m AS month, [(sum(e.now), sum(e.at_run))] AS inputs,
       groupBitXorIf(sipHash64(e.kind, k.nip, if(k.family = '', 'other', k.family)), e.at_run > 0) AS names
FROM (
  SELECT toYYYYMM(day) AS m, kind, sum(n + readded) AS now,
         sumIf(n + readded, ins <= {runs:Array(UInt16)}[indexOf({months:Array(UInt32)}, m)]) AS at_run
  FROM kind_day FINAL
  WHERE ins <= {d:UInt16} AND kind NOT IN one_time_kinds AND day BETWEEN '2020-01-01' AND '2039-12-31'
  GROUP BY m, kind) AS e
LEFT JOIN (SELECT kind, toString(nip) AS nip, toString(family) AS family FROM kinds) AS k ON k.kind = e.kind
GROUP BY month
ORDER BY month
