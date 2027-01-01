-- Of the events of the 30 days up to {day} (sampled.sql): those of pubkeys whose newest relay list names a relay for writing, and how many of
-- them are found there. Of the relays with events alone; relay_id 0: on any of the list. What was said of the month of {day} before is
-- taken away.
INSERT INTO events_on_lists (number, month, relay_id, events, found)
WITH
  recent AS (SELECT pubkey8, relays FROM sampled WHERE number = {number:UInt32} AND day > {day:UInt16} - 30),
  lists AS (
    SELECT toFixedString(substring(w.pubkey, 1, 8), 8) AS pubkey8, groupUniqArray(if(m.relay_id = 0, r.id, m.relay_id) AS relay) AS named
    FROM (SELECT pubkey, url FROM write_relay_span FINAL WHERE valid_to = 18446744073709551615 AND marker IN ('', 'write')) AS w
    INNER JOIN relay_urls AS r ON r.url = w.url
    LEFT JOIN (SELECT relay_url_id, argMax(relay_id, version) AS relay_id FROM relay_of_url WHERE version <= {map:UInt32} GROUP BY relay_url_id) AS m
      ON m.relay_url_id = r.id
    WHERE relay IN (SELECT arrayJoin(relays) FROM recent)
    GROUP BY pubkey8)
SELECT {number:UInt32}, toYYYYMM(toDate({day:UInt16})), relay_id, sum(e) AS events, sum(f) AS found
FROM (
  SELECT x.1 AS relay_id, toInt64(count()) AS e, toInt64(countIf(x.2)) AS f
  FROM recent AS s INNER JOIN lists AS l ON l.pubkey8 = s.pubkey8
  ARRAY JOIN arrayPushBack(arrayMap(r -> (r, has(s.relays, r)), l.named), (toUInt32(0), hasAny(s.relays, l.named))) AS x
  GROUP BY relay_id
  UNION ALL
  SELECT relay_id, -events, -found FROM events_on_lists
  WHERE month = toYYYYMM(toDate({day:UInt16})) AND number IN {stand:Array(UInt32)})
GROUP BY relay_id HAVING events != 0 OR found != 0
