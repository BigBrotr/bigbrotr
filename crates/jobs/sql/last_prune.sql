-- The last prune action that took events, their tags or their sightings, of the kinds {kinds}
-- (docs/spec/statistics.md#lists); 0: none did. With no sighting left a version has another arrival. {keeps}: the table
-- has the lists of a month that was removed whole, and no day reads them in the record. The removal of an author takes
-- the rows of the author out of the table itself.
SELECT max(id) FROM prune_log FINAL
WHERE state = 'done' AND what != 'author' AND (has(tables, 'events') OR has(tables, 'sightings'))
  -- the marked events, which are of any kind, lose their tags at meta
  AND (what NOT IN ('kind', 'level') OR hasAny(JSONExtract(arg, 'kinds', 'Array(UInt16)'), {kinds:Array(UInt16)})
       OR JSONExtractBool(arg, 'marked') AND JSONExtractString(arg, 'to') = 'meta')
  AND NOT ({keeps:Bool} AND what IN ('months', 'keep'))
