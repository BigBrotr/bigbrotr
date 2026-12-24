-- The edges of the run {run} as the computation takes them, by the followed key (docs/spec/statistics.md#rank).
SELECT source, target FROM rank_edges WHERE run = {run:UInt32} ORDER BY target, source
