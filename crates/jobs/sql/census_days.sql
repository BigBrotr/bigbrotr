-- The day of the first round of the census, and that of the end of its last one: each day before that one has ended for
-- the census (docs/spec/statistics.md#reach-cut). No row: no round has finished.
SELECT toUInt16(toDate(min(started))), toUInt16(toDate(max(finished))) FROM rounds HAVING count() > 0
