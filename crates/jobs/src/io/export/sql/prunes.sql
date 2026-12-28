-- The newest action of `prune_log`, and the first one after the id `last` or that has not ended: 0 is none. Not among
-- them the lowering of the marked events: every event keeps its row, and no event of kind 5 or 62, from which the marks
-- come, is lowered (docs/spec/data.md#export, #marked-level); nor one that ended and names no table: it found nothing.
SELECT max(id) AS newest,
       argMinIf(id, id, id > {last:UInt64} OR state = 'running') AS first,
       argMinIf(toString(what), id, id > {last:UInt64} OR state = 'running') AS form,
       argMinIf(arg, id, id > {last:UInt64} OR state = 'running') AS argument
FROM prune_log FINAL
WHERE NOT (what = 'level' AND JSONExtractBool(arg, 'marked')) AND NOT (state = 'done' AND empty(tables))
