-- The first UTC day with a census round, and the end of the last round, ms. No row while there is none.
SELECT toUInt16(toDate(min(started), 'UTC')) AS first, toUnixTimestamp64Milli(max(finished)) AS finished
FROM rounds HAVING count() > 0
