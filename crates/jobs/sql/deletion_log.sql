-- The row of the insert day {d} (docs/spec/statistics.md#deletion-log).
INSERT INTO deletion_log
SELECT toDate({d:UInt16}), {ids_stored:UInt64}, {ids_not_stored:UInt64}, {coordinates:UInt64}, {vanish_requests:UInt64},
       {marked_by_id:UInt64}, {marked_by_coordinate:UInt64}, {marked_by_vanish:UInt64}, fromUnixTimestamp64Milli({sent_ms:Int64})
