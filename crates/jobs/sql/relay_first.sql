-- The events that a relay delivered live on the insert day of their first pair, and those whose first live arrival
-- anywhere came from it, by whether the author declared it as a write relay at created_at, for the insert days {d1} to
-- {d2}, one slice {a} to {b} of created_at with the ids {i} to {j} (docs/spec/statistics.md#relay-first), from
-- day_events, into relay_first_part. The list of an event is the last one before created_at among those stored up to its
-- insert day; with none, or one that is stored with no tags, the author declared nothing that is known. No event of a
-- kind that one-time keys sign: such a key declares no relay, and the created_at of a gift wrap is a random time by its
-- NIP. {canon}: as in day_pairs.sql.
INSERT INTO relay_first_slice
SELECT relay,
       multiIf(created_at < 1577836800, toDate('1970-01-01'), created_at >= 2208988800, toDate('2040-01-01'),
               toStartOfMonth(toDateTime(created_at, 'UTC'))) AS month,
       multiIf(known = 0 OR created_at = 18446744073709551615, 'unknown', (list, relay) IN (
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
               SELECT pubkey FROM day_events
               WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
                 AND x BETWEEN {d1:UInt16} AND {d2:UInt16} AND k_before = 0 AND kind NOT IN one_time_kinds
                 AND fl IS NOT NULL)
             GROUP BY pubkey))), 'yes', 'no') AS declared,
       x AS ins, countIf(fl_relay = relay), count()
FROM (
  SELECT e.created_at AS created_at, e.x AS x, e.fl_relay AS fl_relay, e.lr AS lr, l.list AS list, l.known AS known
  FROM (
    SELECT created_at, pubkey, x, fl_relay, lr FROM day_events
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
      AND x BETWEEN {d1:UInt16} AND {d2:UInt16} AND k_before = 0 AND kind NOT IN one_time_kinds AND fl IS NOT NULL
  ) AS e
  ASOF LEFT JOIN (
    SELECT l.pubkey AS pubkey, d.day AS day, l.t_from AS t_from, min(l.list) AS list,
           argMin(l.tags_known, l.list) AS known
    FROM write_relay_span AS l
    INNER JOIN (
      SELECT DISTINCT pubkey, x AS day FROM day_events
      WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
        AND x BETWEEN {d1:UInt16} AND {d2:UInt16} AND k_before = 0 AND kind NOT IN one_time_kinds AND fl IS NOT NULL
    ) AS d ON d.pubkey = l.pubkey
    WHERE l.url = '' AND l.ins <= d.day AND l.t_from <= {b:UInt64}
      AND l.pubkey IN (  -- as in relay_lag.sql
        SELECT pubkey FROM day_events
        WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
          AND x BETWEEN {d1:UInt16} AND {d2:UInt16} AND k_before = 0 AND kind NOT IN one_time_kinds
          AND fl IS NOT NULL)
    GROUP BY pubkey, day, t_from
  ) AS l ON l.pubkey = e.pubkey AND l.day = e.x AND l.t_from <= e.created_at)
ARRAY JOIN lr AS relay
GROUP BY relay, month, declared, ins
