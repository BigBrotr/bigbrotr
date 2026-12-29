-- The class `relay` of relay_list_stats (docs/spec/statistics.md#relay-list-stats) for the canonical relays {lo} to
-- {hi}, at the end of the insert day {d2}: a list can name every relay of the registry, so all pairs of an author and a
-- relay can be more than the memory holds. In relay_list one URL can stand with two markers.
INSERT INTO relay_list_stats_slice
SELECT 'relay', toString(relay), count(), sum(urls), countIf(writes), countIf(reads), {d2:UInt16}
FROM (
  SELECT l.pubkey, r.relay AS relay, uniqExact(l.url) AS urls, max(l.marker != 'read') AS writes,
         max(l.marker != 'write') AS reads
  FROM relay_list AS l
  INNER JOIN (
    SELECT url, dictGetOrDefault('canon', 'canonical', toUInt64(id), id) AS relay FROM relays
    WHERE relay BETWEEN {lo:UInt32} AND {hi:UInt32}
  ) AS r ON r.url = l.url
  GROUP BY l.pubkey, relay)
GROUP BY relay
