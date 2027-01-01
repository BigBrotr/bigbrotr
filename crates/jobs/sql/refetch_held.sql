-- Of the events of `refetch_months` in one partition, in the slice `slice` of `slices`: those that are, as far as the
-- record knows, still on a relay of `relays`. The word of an import counts where this installation noticed nothing.
SELECT uniqExact(id) AS events
FROM (
  SELECT id, argMax(change_number, (import_id = 0, change_number)) % 2 = 0 AS is_there
  FROM copy_changes
  WHERE _partition_id = {part:String} AND kind = {kind:UInt16} AND relay_url_id IN {relays:Array(UInt32)}
    AND cityHash64(id) % {slices:UInt64} = {slice:UInt64}
    AND (created_at, id) IN (
      SELECT created_at, id
      FROM events FINAL
      WHERE _partition_id = {part:String} AND kind = {kind:UInt16} AND lowered = 0
        AND toInt8(level) < if(content_len > {content_max:UInt32}, least({level:Int8}, 20), {level:Int8})
        AND created_at >= {since:UInt64} AND cityHash64(id) % {slices:UInt64} = {slice:UInt64})
  GROUP BY id, relay_url_id)
WHERE is_there
