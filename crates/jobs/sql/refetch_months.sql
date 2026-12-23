-- The events of a kind below a level that no mark lowered, by partition (docs/spec/cli.md#refetch).
SELECT _partition_id AS part, count() AS events
FROM events FINAL
WHERE kind = {kind:UInt16} AND toInt8(level) < {level:Int8} AND lowered = 0 AND created_at >= {since:UInt64}
GROUP BY part
ORDER BY part
