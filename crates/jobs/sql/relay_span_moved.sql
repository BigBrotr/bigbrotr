-- relay_span up to the insert day {d2} by the loaded relay map, from the rows by the map before
-- (docs/spec/statistics.md#moved): relay_span_was and relay_span_now have the events of the addresses that changed, by
-- each map. A relay that lost none of its four times keeps them, or gets those of the new events; one that lost one is
-- read again from the addresses that it has now, and an alias has none.
INSERT INTO relay_span_next
WITH lost AS (
  SELECT s.relay FROM relay_span AS s FINAL INNER JOIN relay_span_was AS w ON w.relay = s.relay
  WHERE w.first_ca = s.first_ca OR w.last_ca = s.last_ca OR w.first_seen = s.first_seen OR w.last_seen = s.last_seen)
SELECT relay, min(first_ca), max(last_ca), min(first_seen), max(last_seen)
FROM (
  SELECT * FROM relay_span WHERE relay NOT IN lost
  UNION ALL
  SELECT * FROM relay_span_now WHERE relay NOT IN lost
  UNION ALL
  -- as in day_pairs.sql
  SELECT canonical, created_at, created_at, fo, fo
  FROM (
    SELECT created_at, id, dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS canonical,
           argMinIfOrNull(first_seen, (ins, first_seen), src = 0) AS fo
    FROM sightings
    WHERE relay IN (SELECT id FROM relays WHERE network != 'import'
                      AND dictGetOrDefault('canon', 'canonical', toUInt64(id), id) IN lost)
      AND ins <= {d2:UInt16}
      AND NOT has({removed_sg:Array(UInt32)},
                  multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1,
                          toYYYYMM(toDateTime(least(created_at, 4294967295)))))
    GROUP BY created_at, id, canonical))
GROUP BY relay
SETTINGS optimize_aggregation_in_order = 1
