-- The events whose counts the change of map_part can move (docs/spec/statistics.md#moved): those with a sighting on one
-- of its addresses. An event can have more than one row.
INSERT INTO moved_part (created_at, id)
SELECT created_at, id FROM sightings WHERE relay IN (SELECT relay FROM map_part)
