-- How long after its first live arrival anywhere an event arrived live on a relay that its author declared as a write
-- relay at created_at, for the pairs that are new on {d1} to {d2}, one slice {a} to {b} of created_at with the ids {i}
-- to {j} (docs/spec/statistics.md#relay-lag), from day_pairs and day_events, into relay_lag_part. The list of a pair is
-- the last one before created_at among those stored up to the insert day of the pair, so a pair counts by the same list
-- in a rebuild and after another relay map. {canon}: as in day_pairs.sql.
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
  SELECT l.pubkey AS pubkey, d.day AS day, l.t_from AS t_from, min(l.list) AS list
  FROM write_relay_span AS l
  INNER JOIN (
    SELECT DISTINCT pubkey, mi AS day FROM day_pairs
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
      AND mi BETWEEN {d1:UInt16} AND {d2:UInt16} AND ll = mi
  ) AS d ON d.pubkey = l.pubkey
  WHERE l.url = '' AND l.ins <= d.day AND l.t_from <= {b:UInt64}
    AND l.pubkey IN (  -- by the key of the table: the join alone reads every author
      SELECT pubkey FROM day_pairs
      WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
        AND mi BETWEEN {d1:UInt16} AND {d2:UInt16} AND ll = mi)
  GROUP BY pubkey, day, t_from
) AS l ON l.pubkey = p.pubkey AND l.day = p.mi AND l.t_from <= p.created_at
WHERE p.created_at < 18446744073709551615  -- the end of the newest list
  AND (l.list, p.relay) IN (
    SELECT w.list, dictGetOrDefault({canon:String}, 'canonical', toUInt64(r.id), r.id)
    FROM write_relay_span AS w INNER JOIN relays AS r ON r.url = w.url
    -- the lists that held in this slice: an author can have more of them than the memory holds
    WHERE w.marker IN ('', 'write') AND (w.pubkey, w.list) IN (
      SELECT pubkey, arrayJoin(arrayFilter(l -> l.1 >= since, lists)).2
      FROM (
        SELECT pubkey, groupArray((t_from, list)) AS lists,
               maxIf(t_from, t_from <= {a:UInt64} AND ins <= {d1:UInt16}) AS since
        FROM write_relay_span
        WHERE url = '' AND t_from <= {b:UInt64} AND pubkey IN (
          SELECT pubkey FROM day_pairs
          WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
            AND mi BETWEEN {d1:UInt16} AND {d2:UInt16} AND ll = mi)
        GROUP BY pubkey)))
GROUP BY relay, month, b, ins
