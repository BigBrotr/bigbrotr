-- The events of the kinds {kinds} with a copy more than 86,400 s before their created_at, up to the insert day
-- {d2}: the only ones that the future rule can refuse by an arrival (docs/spec/statistics.md#lists), and few. One read
-- of the record for a rebuild of its lists, in which no id is read but theirs.
INSERT INTO list_early_part
SELECT created_at, id FROM copy_changes
WHERE kind IN {kinds:Array(UInt16)} AND change_number = 0 AND insert_day <= {d2:UInt16}
  AND created_at > toUInt64(toUnixTimestamp(noticed_at)) + 86400
