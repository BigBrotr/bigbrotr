-- One row per event and insert day x of {d1} to {d2} on which a pair of the event is new, one slice {a} to {b} of
-- created_at (docs/spec/statistics.md#day-job), from day_pairs. A pair of a removed month that came again moves no
-- count of an event. lives: the pairs with a local live arrival, each with its first one and the insert day of it.
INSERT INTO day_events_slice
WITH arraySort(arrayFilter(t -> t.3 <= x, lives)) AS lv
SELECT created_at, id, kind, x,
       toUInt32(arrayCount(m -> m < x, mis)) AS k_before,
       toUInt32(arrayCount(m -> m <= x, mis)) AS k_after,
       arrayMin(arrayFilter((f, m) -> m <= x, firsts, mis)) AS fs,
       if(empty(lv), NULL, lv[1].1) AS fl,
       if(empty(lv), 0, lv[1].2) AS fl_relay,
       pubkey,
       arrayMap(t -> t.2, arraySort(arrayFilter(t -> t.3 = x, lives))) AS lr
FROM (
  -- an array for each number: the engine adds a tuple to an array row by row
  SELECT created_at, id, any(kind) AS kind, any(pubkey) AS pubkey, groupArray(mi) AS mis, groupArray(p.fs) AS firsts,
         groupArrayIf((assumeNotNull(p.fl), relay, ll), ll > 0) AS lives
  FROM day_pairs AS p
  WHERE readded = 0
    AND created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
  GROUP BY created_at, id
)
ARRAY JOIN arrayDistinct(arrayFilter(m -> m BETWEEN {d1:UInt16} AND {d2:UInt16}, mis)) AS x
-- each part of day_pairs has a block of arrays of its own, and the table can have many small parts
SETTINGS optimize_aggregation_in_order = 1, aggregation_in_order_max_block_bytes = 250000
