-- The end of a count: from this row on its number counts, beside those of before.
INSERT INTO counted (number, day, map, removal, month, wrong, numbers, ended)
SELECT {number:UInt32}, {day:UInt16}, {map:UInt32}, {removal:UInt64}, {month:Nullable(UInt32)}, {wrong:UInt64},
       arrayPushBack((SELECT groupArray((number, day)) FROM (SELECT arrayJoin(numbers) AS n, n.1 AS number, n.2 AS day
                                                            FROM (SELECT numbers FROM counted ORDER BY number DESC LIMIT 1))),
                     ({number:UInt32}, {day:UInt16})), now64(3)
