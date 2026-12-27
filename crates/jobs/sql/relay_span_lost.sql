-- The addresses, by the loaded relay map, of each relay that may have lost its first or last time in relay_span: one whose
-- time is that of an event of relay_span_was, the events that the map before gave it, and of no event of relay_span_now,
-- those that the loaded map gives it (docs/spec/statistics.md#moved). An alias has no address by the loaded map.
INSERT INTO lost_part
SELECT id, dictGetOrDefault('canon', 'canonical', toUInt64(id), id) AS canonical
FROM relays
WHERE network != 'import' AND canonical IN (
  SELECT s.relay FROM relay_span AS s FINAL INNER JOIN relay_span_was AS w ON w.relay = s.relay
  LEFT JOIN relay_span_now AS n ON n.relay = s.relay
  WHERE w.first_ca = s.first_ca AND (n.relay = 0 OR n.first_ca > s.first_ca)
     OR w.last_ca = s.last_ca AND (n.relay = 0 OR n.last_ca < s.last_ca)
     OR w.first_seen = s.first_seen AND ifNull(n.first_seen > s.first_seen, true)
     OR w.last_seen = s.last_seen AND ifNull(n.last_seen < s.last_seen, true))
