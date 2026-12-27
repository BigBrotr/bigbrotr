-- The first live arrival of each new event of the insert days {d1} to {d2}, for one slice {a} to {b} of created_at with
-- the ids {i} to {j} (docs/spec/statistics.md#delay-first), from day_new and day_events, into delay_first_part. A late
-- one, 1 h or more after created_at, keeps its second, the address that it came from and the UTC minute, by which
-- delay_first_sum gives it a class. -1 is every arrival before created_at: a created_at of 2^64 - 1, which a relay can
-- send, has no signed difference.
INSERT INTO delay_first_slice
SELECT toYYYYMM(toDateTime(least(created_at, 4294967295))) AS month, kind,
       multiIf(delay < 0, toInt8(-1), delay = 0, toInt8(0), toInt8(floor(log2(delay)) + 1)) AS b, fi AS ins,
       if(delay >= 3600, address, 0) AS relay, if(delay >= 3600, intDiv(arrived, 60), 0) AS minute,
       if(delay >= 3600, created_at, 0) AS second, count()
FROM (
  SELECT n.created_at AS created_at, n.kind AS kind, n.fi AS fi, e.fa_address AS address, e.arrived AS arrived,
         if(created_at > arrived, -1, toInt64(arrived - created_at)) AS delay
  FROM (
    SELECT created_at, id, kind, fi FROM day_new
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
      AND readded = 0 AND kind != 1059
  ) AS n
  INNER JOIN (
    SELECT created_at, id, x, fa_address, toUInt64(toUnixTimestamp(assumeNotNull(fa))) AS arrived FROM day_events
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
      AND fa IS NOT NULL
  ) AS e ON e.created_at = n.created_at AND e.id = n.id AND e.x = n.fi)
GROUP BY month, kind, b, ins, relay, minute, second
