-- The events of a kind below a level that no mark lowered, by partition (docs/spec/cli.md#refetch). One with more
-- content than `content_max` keeps none at `full`, so `lean`, 20, is as high as it goes.
SELECT _partition_id AS part, count() AS events, sum(content_len) AS bytes, groupUniqArray(toInt8(level)) AS levels
FROM events FINAL
WHERE kind = {kind:UInt16} AND lowered = 0 AND created_at >= {since:UInt64}
  AND toInt8(level) < if(content_len > {content_max:UInt32}, least({level:Int8}, 20), {level:Int8})
GROUP BY part
ORDER BY part
