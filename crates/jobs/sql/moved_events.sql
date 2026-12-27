-- The events whose counts the change of map_part can move (docs/spec/statistics.md#moved): those with a sighting on one
-- of its addresses and, with {lists}, those of the authors with a relay list that names one, for they declared another
-- relay by the other map. An event can have more than one row.
INSERT INTO moved_part (created_at, id)
SELECT created_at, id FROM sightings WHERE relay IN (SELECT relay FROM map_part)
UNION ALL
SELECT created_at, id FROM events
WHERE {lists:Bool} AND pubkey IN (
  SELECT pubkey FROM write_relay_span
  WHERE url IN (SELECT url FROM relays WHERE id IN (SELECT relay FROM map_part)))
