-- How many rows the lists of the kinds {kinds} have, by the first byte of their authors
-- (docs/spec/statistics.md#lists): one per version and one per tag, of the insert days {since} to {d2}. {every}: of
-- every author; else of those with a version in day_new. Only the lengths of the tags are read.
SELECT reinterpretAsUInt8(substring(pubkey, 1, 1)) AS c, count() + sum(length(tags)) AS n
FROM events
WHERE kind IN {kinds:Array(UInt16)} AND insert_day BETWEEN {since:UInt16} AND {d2:UInt16}
  AND ({every:Bool} OR (kind, pubkey) IN (SELECT kind, pubkey FROM day_new WHERE kind IN {kinds:Array(UInt16)}))
GROUP BY c
ORDER BY c
