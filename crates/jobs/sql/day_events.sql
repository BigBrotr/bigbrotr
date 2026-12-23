-- One row per event and insert day x of {d1} to {d2} on which a pair of the event is new, one slice {a} to {b} of
-- created_at (docs/spec/statistics.md#day-job), from day_pairs. A pair of a removed month that came again moves no
-- count of an event.
INSERT INTO day_events_slice
WITH arraySort(t -> (t.3, t.4), arrayFilter(t -> t.5 BETWEEN 1 AND x, ps)) AS lv
SELECT created_at, id, kind, x,
       toUInt32(arrayCount(t -> t.1 < x, ps)) AS k_before,
       toUInt32(arrayCount(t -> t.1 <= x, ps)) AS k_after,
       arrayMin(arrayMap(t -> t.2, arrayFilter(t -> t.1 <= x, ps))) AS fs,
       if(empty(lv), NULL, lv[1].3) AS fl,
       if(empty(lv), 0, lv[1].4) AS fl_relay,
       pubkey,
       arrayMap(t -> t.4, arraySort(t -> (t.3, t.4), arrayFilter(t -> t.5 = x, ps))) AS lr
FROM (
  SELECT created_at, id, any(kind) AS kind, any(pubkey) AS pubkey, groupArray((mi, fs, fl, relay, ll)) AS ps
  FROM day_pairs
  WHERE readded = 0
    AND created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
  GROUP BY created_at, id
)
ARRAY JOIN arrayDistinct(arrayFilter(m -> m BETWEEN {d1:UInt16} AND {d2:UInt16}, arrayMap(t -> t.1, ps))) AS x
