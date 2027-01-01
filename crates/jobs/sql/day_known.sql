-- The body rows stored before the insert day {d1} of the events that the insert days {d1} to {d2} touch, with a
-- change on a relay or a body, for the created_at {a} to {b} and the ids {i} to {j} (docs/spec/statistics.md#day-job), beside
-- the body rows of the days: such an event is not new, and a copy of it has its body. The
-- sets hold 8 bytes of an id and not the key, so one statement takes many slices, and each month is read once; another id
-- with the same 8 bytes is a row that no slice joins. {changes}: with false no change is read: only
-- day_faults asks for the body of a copy.
INSERT INTO day_bodies_slice (kind, pubkey, created_at, id, insert_day, part)
WITH touched AS (
  SELECT created_at, reinterpretAsUInt64(id) AS id8 FROM day_bodies
  WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
  UNION ALL
  SELECT created_at, reinterpretAsUInt64(id) FROM copy_changes
  WHERE {changes:Bool} AND insert_day BETWEEN {d1:UInt16} AND {d2:UInt16}
    AND created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})),
-- of every id of the range: the ids are most of the bytes of a row, and this set needs none
hours AS (
  SELECT intDiv(created_at, 3600) AS hour FROM day_bodies WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64}
  UNION ALL
  SELECT intDiv(created_at, 3600) FROM copy_changes
  WHERE {changes:Bool} AND insert_day BETWEEN {d1:UInt16} AND {d2:UInt16} AND created_at BETWEEN {a:UInt64} AND {b:UInt64})
SELECT kind, pubkey, created_at, id, insert_day, toUInt32(_partition_id)
FROM events
WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
  AND insert_day < {d1:UInt16}
  -- the hours first: an id takes 32 bytes and does not compress, and most months of most days have a few events
  AND intDiv(created_at, 3600) IN (SELECT hour FROM hours)
  AND reinterpretAsUInt64(id) IN (SELECT id8 FROM touched)
