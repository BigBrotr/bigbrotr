-- What says how complete the history of the created_at window [{from}, {to}) is now; the rule is in coverage/window.rs,
-- for a read of one question and for a read of the whole time, which serve keeps. To plan the rule here costs more than
-- to read the rows. It is one statement, so that no epoch comes between its two parts. Rows, each of a canonical relay:
--   one for each access and method and the kinds that were asked: the stretches that its readings got through. Those that
--     overlap or touch are one, so they are few however many the readings are: sorted, the start of one comes after the
--     end that has its place, and its own end follows in `ends`
--   one with no kinds: read_ms, when collect read the relay last, Unix ms
-- {relay}: the one canonical relay that is asked for, 0 for all.
SELECT dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS canonical, toUInt8(access) AS access,
       toUInt8(method) AS method, kinds,
       arrayFilter((x, before, i) -> i = 1 OR x > before, arraySort(groupArray(t_from)) AS a,
                   arraySlice(arrayPushFront(b, 0), 1, length(b)), arrayEnumerate(a)) AS starts,
       arrayFilter((x, next, i) -> i = length(b) OR next > x, arraySort(groupArray(t_to)) AS b,
                   arraySlice(arrayPushBack(a, 0), 2), arrayEnumerate(b)) AS ends,
       toUInt64(0) AS read_ms
FROM read_pieces
WHERE t_from < {to:UInt64} AND t_to > {from:UInt64} AND ({relay:UInt32} = 0 OR canonical = {relay:UInt32})
GROUP BY canonical, access, method, kinds
UNION ALL
SELECT dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS canonical, 0, 0, [], [], [],
       toUInt64(toUnixTimestamp64Milli(max(ended_at)))
FROM readings
WHERE {relay:UInt32} = 0 OR canonical = {relay:UInt32}
GROUP BY canonical
