-- The current follows ({kind} = 3) with (1) and without (0) the follow back, of the chunk {c} of {chunks}
-- (docs/spec/statistics.md#author-dist): the rows of bb.follows, the open rows of list_span. The two follows of a pair of
-- keys are one group, and each follow is one row, so the pair is mutual when its group has two. The group is a hash of 128
-- bits of the two keys in byte order: it takes half the memory of the keys, and no two pairs of a graph share it.
INSERT INTO author_dist_next
SELECT 'mutual', toUInt32(follows = 2) AS b, sum(follows), {d:UInt16}
FROM (
  SELECT count() AS follows
  FROM (
    SELECT sipHash128(least(target, author), greatest(target, author)) AS pair
    FROM list_span FINAL
    WHERE kind = {kind:UInt16} AND t_to = 18446744073709551615 AND target != toFixedString('', 32))
  WHERE reinterpretAsUInt64(pair) % {chunks:UInt64} = {c:UInt64}
  GROUP BY pair)
GROUP BY b
