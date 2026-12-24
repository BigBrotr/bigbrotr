-- The groups that the metrics of the current lists count (docs/spec/statistics.md#author-dist), from one read of the
-- lists: those of bb.follows and bb.mutes, the open rows of list_span. `kind` 3 and 10000: a key of the lists of that
-- kind, with the lists that name it and the keys that it names. `kind` 0: a pair of keys, with the follows between the two.
-- Each is a hash of 128 bits, a pair the one of its two keys in byte order: it takes less room and memory than the keys,
-- and no two groups of a graph share one. The merges fold the rows of a group, not the insert.
INSERT INTO author_dist_part
SELECT part.1 AS kind, part.2 AS key, part.3 AS named, part.4 AS names
FROM (
  SELECT arrayJoin(arrayConcat(
           [(kind, sipHash128(target), 1, 0), (kind, sipHash128(author), 0, 1)],
           if(kind = 3, [(0, sipHash128(least(target, author), greatest(target, author)), 0, 1)], []))) AS part
  FROM list_span FINAL
  WHERE kind IN (3, 10000) AND t_to = 18446744073709551615 AND target != toFixedString('', 32))
SETTINGS optimize_on_insert = 0
