-- The months, as partition values, that the prune actions {what} removed whole, each with the first action that did
-- (docs/spec/statistics.md#day-job, #month-kept).
SELECT arrayJoin(JSONExtract(arg, 'Array(UInt32)')) AS m, min(id) AS prune
FROM prune_log FINAL
WHERE has({what:Array(String)}, toString(what))
GROUP BY m
ORDER BY m
