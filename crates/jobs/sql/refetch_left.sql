-- The events of a kind below a level, by level: `events` of any `created_at` and mark, `scope` of them those that
-- `refetch_months` counts.
SELECT toInt8(level) AS stored, count() AS events, countIf(lowered = 0 AND created_at >= {since:UInt64}) AS scope
FROM events FINAL
WHERE kind = {kind:UInt16} AND toInt8(level) < if(content_len > {content_max:UInt32}, least({level:Int8}, 20), {level:Int8})
GROUP BY stored
ORDER BY stored
