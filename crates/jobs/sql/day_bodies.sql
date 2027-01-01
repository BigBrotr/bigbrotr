-- The body rows of the insert days {d1} to {d2}, copied once for a pass (docs/spec/statistics.md#day-job), so that no
-- slice reads events again: its key begins with the kind and the author, and a slice is a range {a} to {b} of
-- created_at with the ids {i} to {j}. A statement copies whole months, or the authors {p} to {q} of one
-- (docs/spec/statistics.md#one-copy). No grouping: each row of a key is a row here. {bodies}: with false the tags are
-- not read; with true the requests to delete keep them, and an addressable event its d tag. {facets}: with true the
-- kinds 1, 7 and 1984 have what author_counts counts: whether a note is a reply, the key that a reaction is for, the last
-- of its p tags (NIP-25), and the keys that a report names. {kinds}: only these kinds; none: every kind.
INSERT INTO day_bodies_slice
WITH
  arrayFilter(t -> t[1] = 'p' AND length(t) >= 2 AND match(t[2], '^[0-9a-f]{64}$'),
              if({facets:Bool} AND kind IN (7, 1984), tags, [])) AS keys
SELECT kind, pubkey, created_at, id, level,
       if({bodies:Bool} AND kind IN (5, 62), tags, []),
       arrayFirst(t -> t[1] = 'd', if({bodies:Bool} AND kind BETWEEN 30000 AND 39999, tags, []))[2],
       multiIf(
         NOT {facets:Bool} OR level = 'meta', [],
         kind = 1, [('note', if(arrayExists(t -> t[1] = 'e' AND (length(t) < 4 OR t[4] != 'mention'), tags),
                                'reply', 'post'))],
         kind = 7, arrayMap(t -> ('reacted', unhex(t[2])),
                            arrayFilter(t -> unhex(t[2]) != pubkey, arraySlice(keys, -1))),
         kind = 1984, arrayDistinct(arrayMap(t -> ('reported', unhex(t[2])),
                                             arrayFilter(t -> unhex(t[2]) != pubkey, keys))),
         []),
       ver, insert_day, toUInt32(_partition_id)
FROM events
WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
  AND pubkey BETWEEN unhex({p:String}) AND unhex({q:String}) AND insert_day BETWEEN {d1:UInt16} AND {d2:UInt16}
  AND (empty({kinds:Array(UInt16)}) OR kind IN {kinds:Array(UInt16)})
-- Every expression holds a copy of its block, and one granule of 256 events with long tags is 25 MB and more. With the
-- query condition cache the engine reads no block smaller than a granule. {block}: the events of a block, {gathered}: the
-- rows of a part; both fewer after a send that found too little memory (docs/spec/statistics.md#tag-blocks).
SETTINGS max_block_size = {block:UInt64}, min_insert_block_size_rows = {gathered:UInt64}, use_query_condition_cache = 0
