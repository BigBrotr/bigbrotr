-- The end of a count: from this row on its number counts, beside those of before but the ones that it {replaces}.
INSERT INTO counted (number, day, map, removal, month, wrong, numbers, until, sample, ended)
SELECT {number:UInt32}, {day:UInt16}, {map:UInt32}, {removal:UInt64}, {month:Nullable(UInt32)}, {wrong:UInt64},
       arrayPushBack((SELECT groupArray(n) FROM (SELECT arrayJoin(numbers) AS n FROM (SELECT numbers FROM counted ORDER BY number DESC LIMIT 1))
                      WHERE n.1 NOT IN {replaces:Array(UInt32)}),
                     ({number:UInt32}, {state:UInt16})), toDateTime({until:UInt64}), {sample:UInt8}, fromUnixTimestamp64Milli({ended:Int64})
