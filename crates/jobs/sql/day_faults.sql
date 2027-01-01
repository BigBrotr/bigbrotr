-- The events of one slice {a} to {b} with the ids {i} to {j} that can break an invariant of the insert days {d1} to
-- {d2} (docs/spec/data.md#write-chain): one with a change on the days and no body up to {d2}, and one with a body of
-- the days and no change on them. A row of an import pseudo relay is one here, though it makes no pair. The
-- bodies of the days {off} and of the months {unseen} have no copy by design, and a body known before was counted
-- on its first day. Most slices give no row; day_faults_left says which of the rows are faults.
INSERT INTO day_faults_slice
SELECT created_at, id, max(body) AS has_body, min(day) AS insert_day
FROM (
  SELECT created_at, id, 0 AS body, 1 AS seen, insert_day AS day FROM copy_changes
  WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
    AND insert_day BETWEEN {d1:UInt16} AND {d2:UInt16}
  UNION ALL
  SELECT created_at, id, 1, 0, insert_day FROM day_bodies
  WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String}))
GROUP BY created_at, id
HAVING min(if(body = 1, day, 65535)) >= {d1:UInt16} AND max(seen) != has_body
   AND NOT (has_body = 1 AND (has({off:Array(UInt16)}, insert_day)
                              OR has({unseen:Array(UInt32)},
                                     multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1,
                                             toYYYYMM(toDateTime(least(created_at, 4294967295)))))))
