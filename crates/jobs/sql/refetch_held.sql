-- Of the events of `refetch_months` in one partition, in the slice `slice` of `slices`: those that a relay of `relays`
-- served or announced.
SELECT uniqExact(id) AS events
FROM sightings
WHERE _partition_id = {part:String} AND kind = {kind:UInt16} AND relay IN {relays:Array(UInt32)}
  AND cityHash64(id) % {slices:UInt64} = {slice:UInt64}
  AND (created_at, id) IN (
    SELECT created_at, id
    FROM events FINAL
    WHERE _partition_id = {part:String} AND kind = {kind:UInt16} AND lowered = 0
      AND toInt8(level) < if(content_len > {content_max:UInt32}, least({level:Int8}, 20), {level:Int8})
      AND created_at >= {since:UInt64} AND cityHash64(id) % {slices:UInt64} = {slice:UInt64})
