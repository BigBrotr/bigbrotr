-- The body rows of a month, copied once for a run (docs/spec/statistics.md#month-events), so that no slice of
-- month_events reads events again: its key begins with the kind and the author, and a slice is a range {a} to {b} of
-- created_at with the ids {i} to {j}. No grouping: each row of a key up to the insert day {d} is a row here. Of the
-- tags those that event_causes reads.
INSERT INTO month_bodies_slice
SELECT kind, pubkey, created_at, id, content_len,
       arrayFilter(t -> t[1] IN ('d', 'expiration'), tags), ver, ins
FROM events
WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
  AND events.ins <= {d:UInt16}
SETTINGS max_block_size = {block:UInt64}, use_query_condition_cache = 0  -- as in day_bodies.sql
