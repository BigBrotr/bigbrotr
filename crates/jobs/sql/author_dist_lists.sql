-- The keys of the current lists of {kind}, those that have a list and those that a list names: 3 the follows, by the number
-- of their followers and of the keys that they follow; 10000 the mutes, by the keys that mute them
-- (docs/spec/statistics.md#author-dist). The lists are those of bb.follows and bb.mutes, the open rows of list_span. One read
-- counts both ends of a row, and one kind a statement keeps the key of the groups small. The buckets are those of `events`,
-- and 0: none.
INSERT INTO author_dist_next
SELECT m.1 AS metric, if(m.2 = 0, 0, toUInt32(floor(log2(greatest(m.2, 1))) + 1)) AS b, count(), {d:UInt16}
FROM (
  SELECT if({kind:UInt16} = 3, [('followers', countIf(is_named)), ('follows', countIf(NOT is_named))],
            [('muted_by', countIf(is_named))]) AS ms
  FROM (
    SELECT arrayJoin([(target, true), (author, false)]) AS side, side.1 AS key, side.2 AS is_named
    FROM list_span FINAL
    WHERE kind = {kind:UInt16} AND t_to = 18446744073709551615 AND target != toFixedString('', 32))
  GROUP BY key)
ARRAY JOIN ms AS m
GROUP BY metric, b
