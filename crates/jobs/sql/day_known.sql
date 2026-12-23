-- The body rows stored before the insert day {d1} of the events that the insert days {d1} to {d2} touch, with a sighting or a
-- body, for the created_at {a} to {b} and the ids {i} to {j} (docs/spec/statistics.md#day-job): such an event is not new, and
-- its author is the one of a pair whose body came earlier. The set holds 8 bytes of an id and not the key, so one
-- statement takes many slices, and each month is read once; another id with the same 8 bytes is a row that no slice joins.
-- {pairs}: with false no sighting is read, for tables that count bodies alone.
INSERT INTO day_known_slice
SELECT created_at, id, pubkey
FROM events
WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
  AND ins < {d1:UInt16}
  AND reinterpretAsUInt64(id) IN (
    SELECT reinterpretAsUInt64(id) FROM day_bodies
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
    UNION ALL
    SELECT reinterpretAsUInt64(id) FROM sightings
    WHERE {pairs:Bool} AND ins BETWEEN {d1:UInt16} AND {d2:UInt16}
      AND created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String}))
