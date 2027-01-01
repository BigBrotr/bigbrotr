-- The pubkeys by the day of their last event, the days from the first event to the last one, and how many they signed, both as the
-- number of bits. All rows together are all pubkeys.
INSERT INTO pubkey_life (number, month, last, life, signed, pubkeys)
WITH n -> if(n = 0, 0, toUInt8(log2(n)) + 1) AS bits
SELECT number, arrayReduce('argMax', side.2.month, side.2.day) AS month, arrayMax(side.2.day) AS last,
       bits(last - arrayMin(side.2.day)) AS life, bits(arraySum(side.2.events)) AS signed, sum(side.1) AS pubkeys
FROM pubkeys_changed ARRAY JOIN [(-1, was), (1, now)] AS side
WHERE number = {number:UInt32} AND notEmpty(side.2)
GROUP BY number, month, last, life, signed
