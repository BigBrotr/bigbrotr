-- The last prune action that took events, or their tags, of the kinds {kinds} (docs/spec/statistics.md#lists); 0: none
-- did.
SELECT max(id) FROM prune_log FINAL
WHERE state = 'done' AND has(tables, 'events')
  AND (what NOT IN ('kind', 'level') OR hasAny(JSONExtract(arg, 'kinds', 'Array(UInt16)'), {kinds:Array(UInt16)}))
