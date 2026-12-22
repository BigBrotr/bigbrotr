-- The months, as partition values, that the prune actions {what} removed whole (docs/spec/statistics.md#day-job).
SELECT DISTINCT arrayJoin(JSONExtract(arg, 'Array(UInt32)')) AS m
FROM prune_log FINAL
WHERE has({what:Array(String)}, toString(what))
ORDER BY m
