-- relay_span up to the insert day {d2} by the loaded relay map, from the rows by the map before
-- (docs/spec/statistics.md#moved): a relay takes in the times of the events that this map gives it (relay_span_now), one
-- of lost_part is read again from its addresses, and an alias has no row.
INSERT INTO relay_span_next
SELECT relay, min(first_ca), max(last_ca), min(first_seen), max(last_seen)
FROM (
  SELECT * FROM (SELECT * FROM relay_span UNION ALL SELECT * FROM relay_span_now)
  WHERE relay NOT IN (SELECT canonical FROM lost_part) AND relay NOT IN (SELECT relay FROM map_part WHERE now != relay)
  UNION ALL
  -- as in day_pairs.sql
  SELECT canonical, created_at, created_at, fo, fo
  FROM (
    SELECT created_at, id, dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS canonical,
           argMinIfOrNull(first_seen, (ins, first_seen), src = 0) AS fo
    FROM sightings
    WHERE relay IN (SELECT relay FROM lost_part) AND ins <= {d2:UInt16}
      AND NOT has({removed_sg:Array(UInt32)},
                  multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1,
                          toYYYYMM(toDateTime(least(created_at, 4294967295)))))
    GROUP BY created_at, id, canonical))
GROUP BY relay
SETTINGS optimize_aggregation_in_order = 1
