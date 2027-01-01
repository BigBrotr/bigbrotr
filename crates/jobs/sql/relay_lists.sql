-- The newest relay list (kind 10002) of each pubkey: how many name each relay, and how many of them for writing. With relay_id 0 how many
-- name so many relays; 4294967295 are the relays that nobody knows here. What was said of the month of {day} before is taken away.
INSERT INTO relay_lists (number, month, relay_id, relays, pubkeys, writes)
WITH named AS (
  SELECT w.pubkey AS pubkey, w.url AS url, w.marker IN ('', 'write') AS writes,
         multiIf(r.id = 0, 4294967295, m.relay_id = 0, r.id, m.relay_id) AS relay_id
  FROM (SELECT pubkey, url, marker FROM write_relay_span FINAL WHERE valid_to = 18446744073709551615 AND url != '') AS w
  LEFT JOIN relay_urls AS r ON r.url = w.url
  LEFT JOIN (SELECT relay_url_id, argMax(relay_id, version) AS relay_id FROM relay_of_url WHERE version <= {map:UInt32} GROUP BY relay_url_id) AS m
    ON m.relay_url_id = r.id)
SELECT {number:UInt32}, toYYYYMM(toDate({day:UInt16})), relay_id, relays, sum(p) AS pubkeys, sum(w) AS writes
FROM (
  SELECT relay_id, toUInt32(0) AS relays, toInt64(uniqExact(pubkey)) AS p, toInt64(uniqExactIf(pubkey, writes)) AS w FROM named GROUP BY relay_id
  UNION ALL
  SELECT 0, n, toInt64(count()), toInt64(countIf(writes)) FROM (SELECT toUInt32(uniqExact(url)) AS n, max(writes) AS writes FROM named GROUP BY pubkey) GROUP BY n
  UNION ALL
  SELECT relay_id, relays, -pubkeys, -writes FROM relay_lists
  WHERE month = toYYYYMM(toDate({day:UInt16})) AND number IN {stand:Array(UInt32)})
GROUP BY relay_id, relays HAVING pubkeys != 0 OR writes != 0
