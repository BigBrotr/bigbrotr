-- What the audits of the insert days {d1} to {d2} found gone and back, per canonical relay, audit month, month of created_at
-- and day, for one slice {a} to {b} of created_at with the ids {i} to {j}, into relay_removal_month_part
-- (docs/spec/statistics.md#relay-removal-month): the gone rows by removal cause. The causes read current and deletion as
-- they are after the day {d2}. An event of a restricted kind counts for nothing.
INSERT INTO relay_removal_month_slice (relay, month, w_month, ins, superseded, deleted, expired, unexplained, back)
SELECT relay, toYYYYMM(at) AS month, toYYYYMM(toDateTime(least(created_at, 4294967295))) AS w_month,
       ins,
       countIf(what = 'superseded'), countIf(what = 'deleted'), countIf(what = 'expired'), countIf(what = 'unexplained'),
       countIf(what = 'back')
FROM (
  SELECT relay, at, ins, created_at, toString(cause) AS what
  FROM gone_causes(a = {a:UInt64}, b = {b:UInt64}, i = {i:String}, j = {j:String}, d1 = {d1:UInt16}, d2 = {d2:UInt16})
  UNION ALL
  SELECT dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay), at, ins, created_at, 'back'
  FROM transitions FINAL
  WHERE state = 'back' AND created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
    AND ins BETWEEN {d1:UInt16} AND {d2:UInt16}
    AND (created_at, id) NOT IN (
      SELECT created_at, id FROM events
      WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
        AND kind IN (SELECT kind FROM kinds WHERE has(marks, 'restricted'))
        AND (created_at, id) IN (
          SELECT created_at, id FROM transitions
          WHERE state = 'back' AND created_at BETWEEN {a:UInt64} AND {b:UInt64}
            AND id BETWEEN unhex({i:String}) AND unhex({j:String}) AND ins BETWEEN {d1:UInt16} AND {d2:UInt16}))
)
GROUP BY relay, month, w_month, ins
