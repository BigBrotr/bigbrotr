-- The rows of the run {run} in rank_edges and in rank (docs/spec/statistics.md#rank).
SELECT assumeNotNull((SELECT count() FROM rank_edges WHERE run = {run:UInt32})),
       assumeNotNull((SELECT count() FROM rank WHERE run = {run:UInt32}))
