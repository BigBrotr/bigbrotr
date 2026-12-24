-- The new pairs of each author and relay per insert day (docs/spec/statistics.md#author-relay), from day_pairs. The
-- kinds of one-time keys are left out, so every key is an author, and so is a pair whose event has no body row. The
-- restricted kinds have rows of their own. {into}: author_relay_next, or the author_relay_part of a rebuild
-- (docs/spec/statistics.md#rebuild).
INSERT INTO {into:Identifier}
SELECT toFixedString(substring(pubkey, 1, 8), 8) AS pk8, relay, mi, has({restricted:Array(UInt16)}, kind) AS of_party, count()
FROM day_pairs
WHERE mi BETWEEN {d1:UInt16} AND {d2:UInt16} AND readded = 0 AND kind NOT IN one_time_kinds AND pubkey != toFixedString('', 32)
GROUP BY pk8, relay, mi, of_party
