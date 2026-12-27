-- How long after its first live arrival anywhere an event arrived live on a relay that its author declared as a write
-- relay at created_at, for the pairs that are new on {d1} to {d2}, one slice {a} to {b} of created_at with the ids {i}
-- to {j} (docs/spec/statistics.md#relay-lag), from day_pairs and day_events, into relay_lag_part. The version of a list
-- that held at created_at is the last one before it, and it counts once also when it names two addresses of the relay.
-- {canon}: as in day_pairs.sql.
INSERT INTO relay_lag_slice
SELECT p.relay AS relay, toYYYYMM(toDateTime(least(p.created_at, 4294967295))) AS month,
       if(p.lag = 0, toInt8(0), toInt8(floor(log2(p.lag)) + 1)) AS b, p.mi AS ins, count()
FROM (
  SELECT p.created_at AS created_at, p.relay AS relay, p.pubkey AS pubkey, p.mi AS mi,
         dateDiff('millisecond', e.fl, p.fl) AS lag
  FROM (
    SELECT created_at, id, relay, pubkey, mi, assumeNotNull(fl) AS fl FROM day_pairs
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
      AND mi BETWEEN {d1:UInt16} AND {d2:UInt16} AND ll = mi AND readded = 0
  ) AS p
  INNER JOIN (
    SELECT created_at, id, x, assumeNotNull(fl) AS fl FROM day_events
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
  ) AS e ON e.created_at = p.created_at AND e.id = p.id AND e.x = p.mi
) AS p
ASOF INNER JOIN (
  SELECT w.pubkey AS pubkey, dictGetOrDefault({canon:String}, 'canonical', toUInt64(r.id), r.id) AS relay,
         w.t_from AS t_from, w.t_to AS t_to
  FROM write_relay_span AS w FINAL INNER JOIN relays AS r ON r.url = w.url
  WHERE w.t_from < w.t_to AND w.marker IN ('', 'write') AND w.pubkey IN (
    SELECT pubkey FROM day_pairs
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
      AND mi BETWEEN {d1:UInt16} AND {d2:UInt16} AND ll = mi)
) AS w ON w.pubkey = p.pubkey AND w.relay = p.relay AND w.t_from <= p.created_at
WHERE p.created_at < w.t_to
GROUP BY relay, month, b, ins
