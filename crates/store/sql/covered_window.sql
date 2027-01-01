-- What says how complete the history of the created_at window [{from}, {to}) is now; the rule is in coverage/window.rs,
-- for a read of one question and for a read of the whole time, which serve keeps. To plan the rule here costs more than
-- to read the rows. It is one statement, so that no epoch comes between its two parts. Rows, each of a whole relay, over all its URLs:
--   one for each set of kinds that was asked: the stretches that its readings got through, by any method. Those that
--     overlap or touch are one, so they are few however many the readings are: sorted, the start of one comes after the
--     end that has its place, and its own end follows in `ends`
--   one with no kinds: read_ms, when collect read the relay last, Unix ms
-- {relay_id}: the one relay that is asked for, 0 for all.
SELECT dictGetOrDefault('relay_of_url_now', 'relay_id', toUInt64(relay_url_id), relay_url_id) AS relay_id, kinds,
       arrayFilter((x, before, i) -> i = 1 OR x > before, arraySort(groupArray(created_from)) AS a,
                   arraySlice(arrayPushFront(b, 0), 1, length(b)), arrayEnumerate(a)) AS starts,
       arrayFilter((x, next, i) -> i = length(b) OR next > x, arraySort(groupArray(created_to)) AS b,
                   arraySlice(arrayPushBack(a, 0), 2), arrayEnumerate(b)) AS ends,
       toUInt64(0) AS read_ms
FROM read_pieces
WHERE created_from < {to:UInt64} AND created_to > {from:UInt64} AND ({relay_id:UInt32} = 0 OR relay_id = {relay_id:UInt32})
GROUP BY relay_id, kinds
UNION ALL
SELECT dictGetOrDefault('relay_of_url_now', 'relay_id', toUInt64(relay_url_id), relay_url_id) AS relay_id, [], [], [],
       toUInt64(toUnixTimestamp64Milli(max(ended_at)))
FROM readings
WHERE {relay_id:UInt32} = 0 OR relay_id = {relay_id:UInt32}
GROUP BY relay_id
