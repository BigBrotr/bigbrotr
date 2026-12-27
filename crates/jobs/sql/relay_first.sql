-- The events that a relay delivered live on the insert day of their first pair, and those whose first live arrival
-- anywhere came from it, by whether the author declared it as a write relay at created_at, for the insert days {d1} to
-- {d2}, one slice {a} to {b} of created_at with the ids {i} to {j} (docs/spec/statistics.md#relay-first), from
-- day_events, into relay_first_part. An author with no list at that time, or one that is stored with no tags, declared
-- nothing that is known. No event of a kind that one-time keys sign: such a key declares no relay, and the created_at of
-- a gift wrap is a random time by its NIP. {canon}: as in day_pairs.sql.
INSERT INTO relay_first_slice
SELECT relay,
       multiIf(e.created_at < 1577836800, toDate('1970-01-01'), e.created_at >= 2208988800, toDate('2040-01-01'),
               toStartOfMonth(toDateTime(e.created_at, 'UTC'))) AS month,
       multiIf(w.known = 0 OR e.created_at >= w.t_to, 'unknown', has(w.relays, relay), 'yes', 'no') AS declared,
       e.x AS ins, countIf(e.fl_relay = relay), count()
FROM (
  SELECT created_at, pubkey, x, fl_relay, lr FROM day_events
  WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
    AND x BETWEEN {d1:UInt16} AND {d2:UInt16} AND k_before = 0 AND kind NOT IN one_time_kinds AND fl IS NOT NULL
) AS e
ASOF LEFT JOIN (
  SELECT w.pubkey AS pubkey, w.t_from AS t_from, max(w.t_to) AS t_to, max(w.tags_known) AS known,
         groupUniqArrayIf(dictGetOrDefault({canon:String}, 'canonical', toUInt64(r.id), r.id), r.id != 0) AS relays
  FROM write_relay_span AS w FINAL LEFT JOIN relays AS r ON r.url = w.url
  WHERE w.t_from < w.t_to AND w.marker IN ('', 'write') AND w.pubkey IN (
    SELECT pubkey FROM day_events
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
      AND x BETWEEN {d1:UInt16} AND {d2:UInt16} AND k_before = 0 AND kind NOT IN one_time_kinds AND fl IS NOT NULL)
  GROUP BY w.pubkey, w.t_from
) AS w ON w.pubkey = e.pubkey AND w.t_from <= e.created_at
ARRAY JOIN e.lr AS relay
GROUP BY relay, month, declared, ins
