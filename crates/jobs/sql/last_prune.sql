-- The last prune action that took events, their tags or their sightings, of the kinds {kinds}
-- (docs/spec/statistics.md#lists); 0: none did. With no sighting left a version has another arrival.
SELECT max(id) FROM prune_log FINAL
WHERE state = 'done' AND (has(tables, 'events') OR has(tables, 'sightings'))
  -- the marked events, which are of any kind, lose their tags at meta
  AND (what NOT IN ('kind', 'level') OR hasAny(JSONExtract(arg, 'kinds', 'Array(UInt16)'), {kinds:Array(UInt16)})
       OR JSONExtractBool(arg, 'marked') AND JSONExtractString(arg, 'to') = 'meta')
