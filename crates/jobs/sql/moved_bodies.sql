-- The body rows of the events of moved_part, for one slice {a} to {b} of created_at with the ids {i} to {j}
-- (docs/spec/statistics.md#moved): the author is what the counts need of them. The set holds 8 bytes of an id, as in
-- day_known.sql, so one statement takes many slices; another id with the same 8 bytes is a row that no slice joins.
INSERT INTO events_slice (kind, pubkey, created_at, id, content_len, level, ver, ins)
SELECT kind, pubkey, created_at, id, content_len, level, ver, ins
FROM events
WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
  AND reinterpretAsUInt64(id) IN (
    SELECT reinterpretAsUInt64(id) FROM moved_part
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String}))
