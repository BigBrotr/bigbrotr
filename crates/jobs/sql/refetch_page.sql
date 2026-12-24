-- The next events of `refetch_months` in one partition, in key order after (`pubkey`, `at`, `id`).
SELECT pubkey, created_at, id
FROM events FINAL
WHERE _partition_id = {part:String} AND kind = {kind:UInt16} AND lowered = 0
  AND toInt8(level) < if(content_len > {content_max:UInt32}, least({level:Int8}, 20), {level:Int8})
  AND created_at >= {since:UInt64}
  AND pubkey >= toFixedString(unhex({pubkey:String}), 32)
  AND (pubkey, created_at, id) > (toFixedString(unhex({pubkey:String}), 32), {at:UInt64},
                                  toFixedString(unhex({id:String}), 32))
ORDER BY pubkey, created_at, id
LIMIT {rows:UInt64}
