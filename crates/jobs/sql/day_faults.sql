-- The events of one slice {a} to {b} with the ids {i} to {j} that can break an invariant of the insert days {d1} to {d2}
-- (docs/spec/data.md#write-chain): one with a sighting on the days and no body up to {d2}, and one with a body of the days
-- and no sighting on them. A sighting of an import pseudo relay is one here, though it makes no pair. The bodies of the
-- days {off} and of the months {unseen} have no sighting by design, and a body known before was counted on its first day.
-- Most slices give no row; day_faults_left says which
-- of the rows are faults.
INSERT INTO day_faults_slice
SELECT created_at, id, max(body) AS has_body, min(day) AS ins
FROM (
  SELECT created_at, id, 0 AS body, 0 AS known, 1 AS seen, ins AS day FROM sightings
  WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
    AND ins BETWEEN {d1:UInt16} AND {d2:UInt16}
  UNION ALL
  SELECT created_at, id, 1, 0, 0, ins FROM day_bodies
  WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
  UNION ALL
  SELECT created_at, id, 0, 1, 0, {d2:UInt16} FROM day_known
  WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String}))
GROUP BY created_at, id
HAVING max(known) = 0 AND max(seen) != has_body
   AND NOT (has_body = 1 AND (has({off:Array(UInt16)}, ins)
                              OR has({unseen:Array(UInt32)},
                                     multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1,
                                             toYYYYMM(toDateTime(least(created_at, 4294967295)))))))
