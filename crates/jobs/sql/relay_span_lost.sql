-- The addresses, by the loaded relay map, of each relay that may have lost its first or last time in relay_span: one that
-- an address left, and whose time is that of an event of relay_span_was, the events that the map before gave it
-- (docs/spec/statistics.md#moved). An alias has no address by the loaded map.
INSERT INTO lost_part
SELECT id, dictGetOrDefault('canon', 'canonical', toUInt64(id), id) AS canonical
FROM relays
WHERE network != 'import' AND canonical IN (
  SELECT s.relay FROM relay_span AS s FINAL INNER JOIN relay_span_was AS w ON w.relay = s.relay
  WHERE s.relay IN (SELECT was FROM map_part)
    AND (w.first_ca = s.first_ca OR w.last_ca = s.last_ca OR w.first_seen = s.first_seen OR w.last_seen = s.last_seen))
