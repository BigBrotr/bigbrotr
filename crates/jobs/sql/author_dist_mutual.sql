-- The current follows with (1) and without (0) the follow back (docs/spec/statistics.md#author-dist): the rows of bb.follows,
-- the open rows of list_span. A pair of keys that follow each other has two rows, and one row is there once, so the pair is
-- mutual when its group has two. The group is a hash of 128 bits of the two keys in byte order: half the memory of the keys,
-- and no two pairs of one graph share it.
INSERT INTO author_dist_next
SELECT 'mutual', toUInt32(follows = 2) AS b, sum(follows), {d:UInt16}
FROM (
  SELECT count() AS follows FROM list_span FINAL
  WHERE kind = 3 AND t_to = 18446744073709551615 AND target != toFixedString('', 32)
  GROUP BY sipHash128(least(target, author), greatest(target, author)))
GROUP BY b
